use anyhow::Context;
use rkvm_net::mdns::{Mdns, MdnsListenOptions, MdnsOptions};
use rustkvm::cli::Cli;
use rustkvm::hardware::usb::storage as virtual_media;
use rustkvm::hardware::{hw, jiggler, tuning, usb};
use rustkvm::{cloud, config, failsafe, mqtt, network, observability, tls, video, web};
use tokio::signal;
use tokio::task::JoinHandle;
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{Level, error, info, warn};

static MDNS: once_cell::sync::OnceCell<Mdns> = once_cell::sync::OnceCell::new();

async fn init_mdns(hostname: &str) -> anyhow::Result<()> {
    let fqdn = format!("{}.local", hostname);

    let mdns = Mdns::new(MdnsOptions {
        local_names: vec![hostname.to_string(), fqdn],
        listen_options: MdnsListenOptions { ipv4: true, ipv6: true },
    })?;

    MDNS.set(mdns).map_err(|_| anyhow::anyhow!("Failed to initialize mDNS"))?;

    Ok(())
}

fn init_tracing(cli: &Cli) {
    use std::io::IsTerminal;

    use rustkvm::observability::log_file::{self, RotatingLog};
    use tracing_subscriber::Layer;
    use tracing_subscriber::filter::EnvFilter;
    use tracing_subscriber::fmt::writer::BoxMakeWriter;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let log_level = cli.logging.log_level.parse::<Level>().unwrap_or(Level::INFO);
    let default_directive =
        rustkvm::observability::default_filter_directive(&log_level.to_string().to_lowercase());
    let env_filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(&default_directive))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    let (filter, reload_handle) = tracing_subscriber::reload::Layer::new(env_filter);
    rustkvm::observability::install_log_reload_handle(reload_handle);

    // Colour and the multi-line pretty format are for a person at a terminal;
    // a log file gets one plain line per event so it can be grepped.
    let log_file = cli.logging.log_file.as_ref().and_then(|path| {
        match RotatingLog::open(path, log_file::DEFAULT_MAX_BYTES) {
            Ok(log) => Some(log),
            Err(e) => {
                eprintln!("cannot open log file {}: {e}; logging to stdout", path.display());
                None
            }
        }
    });
    let interactive = log_file.is_none() && std::io::stdout().is_terminal();
    let writer = match log_file {
        Some(log) => BoxMakeWriter::new(log),
        None => BoxMakeWriter::new(std::io::stdout),
    };

    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(interactive && !cli.logging.log_no_color);
    // Source locations only where they are readable: in a file they are the
    // full registry path for every dependency, and the target already names
    // the module.
    let fmt_layer = if cli.logging.log_json {
        fmt_layer.json().with_file(true).with_line_number(true).boxed()
    } else if interactive {
        fmt_layer.pretty().with_file(true).with_line_number(true).boxed()
    } else {
        fmt_layer.boxed()
    };

    tracing_subscriber::registry()
        .with(filter)
        .with(rustkvm::observability::log_buffer::layer())
        .with(fmt_layer)
        .init();
}

fn main() -> anyhow::Result<()> {
    // SAFETY: this runs before the tokio runtime is built below, i.e. while the
    // process is still single-threaded, so there is no concurrent reader of the
    // environment and `set_var` cannot race. GStreamer reads these on its worker
    // threads later, long after they are set. (Done before `parse_args`/`dotenv`,
    // neither of which spawns threads, to keep the single-threaded guarantee.)
    unsafe {
        std::env::set_var("GST_VIDEO_CONVERT_USE_RGA", "1");
        std::env::set_var("GST_VIDEO_FLIP_USE_RGA", "1");
    }

    let cli = Cli::parse_args();
    dotenvy::dotenv().ok();
    init_tracing(&cli);

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| anyhow::anyhow!("failed to build tokio runtime: {e}"))?
        .block_on(async_main(cli))
}

async fn async_main(cli: Cli) -> anyhow::Result<()> {
    cli.validate()?;

    cli.print_summary();

    if cli.dry_run {
        info!("Dry-run mode: configuration valid, exiting");
        return Ok(());
    }

    // Before the watchdog is armed: until a handler exists SIGTERM kills the
    // app on the spot, and an armed watchdog nobody feeds reboots the device.
    let mut sigterm = signal::unix::signal(signal::unix::SignalKind::terminate())
        .map_err(|e| anyhow::anyhow!("failed to create SIGTERM signal handler: {e}"))?;
    let wd_cancel = CancellationToken::new();
    let mut wd_task = None;

    tokio::select! {
        result = run(&cli, &wd_cancel, &mut wd_task) => {
            if let Err(e) = result {
                error!("Startup failed: {e:#}");
                // As at the end of this function: never wait for the runtime.
                std::process::exit(1);
            }
            info!("Web server stopped");
        }
        _ = signal::ctrl_c() => {
            info!("Received Ctrl+C, shutting down...");
        }
        _ = sigterm.recv() => {
            info!("Received SIGTERM, shutting down...");
        }
    }

    info!("Starting graceful shutdown...");

    wd_cancel.cancel();
    if let Some(task) = wd_task {
        let _ = task.await;
    }
    if let Err(e) = hw::disarm_watchdog() {
        warn!("Failed to disarm watchdog (extra safety attempt): {}", e);
    }

    // A press cut short by the exit would leave the button held down.
    if let Err(e) = rustkvm::power::unmount_atx_control() {
        warn!("Failed to release the ATX buttons: {e:#}");
    }

    if tokio::time::timeout(SHUTDOWN_LIMIT, video::shutdown_video_pipeline()).await.is_err() {
        warn!("Video pipeline did not stop in time; exiting anyway");
    }

    info!("Shutdown complete");

    // GStreamer's glib thread pool and the HID threads are not tokio tasks, so
    // they are never joined; dropping the multi-thread runtime would also
    // block until any in-flight `spawn_blocking` work finishes. The watchdog is
    // already disarmed and all critical state is flushed, so terminate immediately
    // rather than risk hanging teardown — a half-dead lingering process previously
    // tripped the hardware watchdog on the next launch.
    std::process::exit(0)
}

/// `S99rustkvm stop` gives up after 10 s, and with it the deploy or restart.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(8);

/// Starts everything, then serves until the web server stops.
async fn run(
    cli: &Cli,
    wd_cancel: &CancellationToken,
    wd_task: &mut Option<JoinHandle<()>>,
) -> anyhow::Result<()> {
    failsafe::check_failsafe_reason();
    if failsafe::is_active() {
        if let Some(state) = failsafe::get_state() {
            warn!(reason = %state.reason, "failsafe mode activated");
        }
    }

    tuning::apply_rk3588_tuning().await;

    if let Err(e) = rkvm_core::time_sync::sync_time_once().await {
        warn!("Time sync failed (non-fatal if clock already correct): {}", e);
    }
    rkvm_core::time_sync::spawn_periodic_resync(tokio::time::Duration::from_secs(3600));

    config::init_config().await?;
    apply_saved_log_level(cli).await;

    if let Err(e) = network::init_network(&cli.network.mdns_hostname).await {
        warn!("Failed to apply system hostname: {}", e);
    }
    network::spawn_state_monitor(tokio::time::Duration::from_secs(30));

    let path_warnings = config::validate_hardware_paths().await;
    if !path_warnings.is_empty() {
        info!("{} hardware path issues detected (non-fatal)", path_warnings.len());
    }
    let token = wd_cancel.clone();
    *wd_task = Some(tokio::spawn(async move {
        if let Err(e) = hw::run_watchdog(token).await {
            warn!("Watchdog task exited with error: {}", e);
        }
    }));

    tls::init().await?;
    observability::init_prometheus();

    hw::log_previous_kernel_crashes();
    let _usb = usb::init_usb();
    rustkvm::power::restore_active_extension().await;

    video::init_video_state_updater().await?;

    info!("Initializing native video pipeline with CLI configuration...");
    if let Err(e) = video::start_native_video_with_cli(cli).await {
        warn!("Failed to start native video pipeline: {}", e);
    } else {
        info!("Native video pipeline started successfully");
    }

    video::spawn_video_supervisor();

    if let Err(e) = virtual_media::set_initial_virtual_media_state().await {
        warn!("Failed to set initial virtual media state: {}", e);
    }

    if let Err(e) = virtual_media::ensure_images_folder().await {
        warn!("Failed to ensure images folder: {}", e);
    }

    jiggler::run_jiggler_cron_tab().await;

    tokio::spawn(mqtt::start_mqtt());

    if !cli.network.mdns_disable {
        init_mdns(&cli.network.mdns_hostname).await?;
    }

    let web_handle = web::init().await?;

    if !cli.network.cloud_disable {
        tokio::spawn(async {
            let cloud_manager = cloud::manager::get_cloud_manager();
            if let Err(e) = cloud_manager.start_connection_loop().await {
                error!("Cloud connection loop failed: {}", e);
            }
        });
    }

    info!("RustKVM system initialized successfully. Waiting for shutdown signal...");

    web_handle.await.context("web server task failed")
}

/// `setDefaultLogLevel` saves the level in the config; apply it after a
/// restart unless the command line or `RUST_LOG` chose one.
async fn apply_saved_log_level(cli: &Cli) {
    if std::env::var_os("RUST_LOG").is_some() || !cli.logging.log_level.eq_ignore_ascii_case("info")
    {
        return;
    }
    let saved = config::get_config_manager().get().await.default_log_level;
    if saved.eq_ignore_ascii_case("info") {
        return;
    }
    match observability::set_log_filter(&saved) {
        Ok(()) => info!("Applied saved log level {saved}"),
        Err(e) => warn!("Saved log level {saved:?} not applied: {e}"),
    }
}

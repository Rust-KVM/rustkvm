use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use libc::{CLOCK_REALTIME, clock_settime, timespec};
use reqwest::header;
use tracing::{debug, info, warn};

use crate::error::{Error, Result};

/// An HTTP `Date` header has one-second resolution, so it can only tell that
/// the clock is badly wrong (no RTC battery, NTP blocked). Within this margin
/// the clock is left to the NTP daemon: stepping it here would undo a
/// sub-millisecond sync and make wall-clock time jump every resync.
pub const STEP_THRESHOLD: chrono::TimeDelta = chrono::TimeDelta::seconds(3);

const FIRST_RETRY: Duration = Duration::from_secs(15);

pub fn needs_step(offset: chrono::TimeDelta) -> bool {
    offset.abs() > STEP_THRESHOLD
}

fn system_time_to_timespec(st: SystemTime) -> Result<timespec> {
    let dur = st.duration_since(UNIX_EPOCH)?;
    Ok(timespec {
        tv_sec: dur.as_secs() as libc::time_t,
        tv_nsec: dur.subsec_nanos() as libc::c_long,
    })
}

fn set_system_time(dt: DateTime<Utc>) -> Result<()> {
    let ts = system_time_to_timespec(SystemTime::from(dt))?;
    // SAFETY: `clock_settime` reads a single `timespec` through the pointer; `ts` is
    // a fully-initialised local that outlives the call, and `CLOCK_REALTIME` is a
    // valid clock id. The return code is checked below.
    let rc = unsafe { clock_settime(CLOCK_REALTIME, &ts as *const timespec) };
    if rc != 0 {
        return Err(Error::ClockSettime(std::io::Error::last_os_error()));
    }
    Ok(())
}

async fn http_date_with_rtt(
    url: &str,
    client: &reqwest::Client,
    method: &str,
) -> Result<DateTime<Utc>> {
    let t0 = SystemTime::now();
    let resp = match method {
        "HEAD" => client.head(url).send().await?,
        _ => client.get(url).send().await?,
    };
    let t1 = SystemTime::now();

    let date_hdr = resp
        .headers()
        .get(header::DATE)
        .ok_or(Error::MissingDateHeader)?
        .to_str()
        .map_err(Error::InvalidDateHeader)?;

    let srv_time = httpdate::parse_http_date(date_hdr)
        .map_err(|source| Error::ParseDate { date: date_hdr.to_string(), source })?;

    let rtt = t1.duration_since(t0).unwrap_or(Duration::ZERO);
    let corrected = srv_time + rtt / 2;

    Ok(DateTime::<Utc>::from(corrected))
}

pub async fn sync_time_once() -> Result<()> {
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .https_only(false)
        .timeout(Duration::from_secs(3))
        .tcp_keepalive(Duration::from_secs(30))
        .user_agent("rustkvm/timesync")
        .build()?;

    let urls_env = std::env::var("TIME_SYNC_URLS").ok();
    let urls: Vec<String> = urls_env
        .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
        .unwrap_or_else(|| {
            vec![
                "http://www.gstatic.com/generate_204".to_string(),
                "http://cp.cloudflare.com/".to_string(),
                "http://edge-http.microsoft.com/captiveportal/generate_204".to_string(),
            ]
        });

    for u in urls.iter() {
        let dt = match http_date_with_rtt(u, &client, "HEAD").await {
            Ok(dt) => dt,
            Err(e1) => match http_date_with_rtt(u, &client, "GET").await {
                Ok(dt) => dt,
                Err(e2) => {
                    debug!("HTTP time source failed: {} (HEAD: {}; GET: {})", u, e1, e2);
                    continue;
                }
            },
        };
        let offset = dt.signed_duration_since(Utc::now());
        if needs_step(offset) {
            set_system_time(dt)?;
            info!(
                offset_ms = offset.num_milliseconds(),
                "Clock stepped from HTTP Date(+1/2RTT): {} (url: {})", dt, u
            );
        } else {
            debug!(offset_ms = offset.num_milliseconds(), url = %u, "clock agrees with HTTP Date");
        }
        return Ok(());
    }

    Err(Error::AllSourcesFailed)
}

/// Checks the clock now and then every `period`, in the background: without
/// internet access one round takes up to 18 s of timeouts, which must not hold
/// up the video and the web UI. A failed check (no network yet, offline LAN) is
/// repeated sooner, with growing pauses.
pub fn spawn(period: Duration) {
    tokio::spawn(async move {
        let mut retry = FIRST_RETRY;
        loop {
            let pause = match sync_time_once().await {
                Ok(()) => {
                    retry = FIRST_RETRY;
                    period
                }
                Err(e) => {
                    warn!("HTTP time check failed, next try in {} s: {e}", retry.as_secs());
                    let pause = retry;
                    retry = (retry * 2).min(period);
                    pause
                }
            };
            tokio::time::sleep(pause).await;
        }
    });
}

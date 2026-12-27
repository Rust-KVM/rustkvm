use std::path::Path;

use rkvm_net::ports::{Port, ports_in};

fn add_interface(root: &Path, name: &str, state: &str, physical: bool) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("address"), "02:00:00:00:00:01\n").unwrap();
    std::fs::write(dir.join("operstate"), format!("{state}\n")).unwrap();
    if physical {
        std::fs::create_dir(dir.join("device")).unwrap();
    }
}

#[test]
fn lists_physical_ports_with_and_without_a_cable() {
    let sys = tempfile::tempdir().unwrap();
    add_interface(sys.path(), "eth1", "up", true);
    add_interface(sys.path(), "eth0", "down", true);
    add_interface(sys.path(), "lo", "unknown", false);
    add_interface(sys.path(), "tailscale0", "unknown", false);

    let port = |name: &str, link_up| Port {
        name: name.to_string(),
        mac: "02:00:00:00:00:01".to_string(),
        link_up,
        ipv4: vec![],
    };
    assert_eq!(ports_in(sys.path(), &[]), [port("eth0", false), port("eth1", true)]);
    assert_eq!(ports_in(&sys.path().join("missing"), &[]), []);
}

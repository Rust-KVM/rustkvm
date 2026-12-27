use chrono::{DateTime, TimeDelta, Utc};
use rustkvm::tls::{Identity, IdentityStore};

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_798_000_000, 0).unwrap()
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(ToString::to_string).collect()
}

fn key_pair_pem() -> String {
    rcgen::KeyPair::generate().unwrap().serialize_pem()
}

#[tokio::test]
async fn self_signed_certificate_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let names = names(&["rustkvm", "rustkvm.local", "192.168.1.6"]);
    let first = IdentityStore::new(dir.path()).self_signed(&names, now()).await.unwrap();
    let second = IdentityStore::new(dir.path()).self_signed(&names, now()).await.unwrap();
    assert_eq!(first, second);

    // One port without a cable: the certificate still covers what is left.
    let fewer = &names[..2];
    let third = IdentityStore::new(dir.path()).self_signed(fewer, now()).await.unwrap();
    assert_eq!(first, third);
}

#[tokio::test]
async fn self_signed_certificate_follows_a_new_address() {
    let dir = tempfile::tempdir().unwrap();
    let store = IdentityStore::new(dir.path());
    let before = store.self_signed(&names(&["rustkvm.local"]), now()).await.unwrap();
    let with_address = names(&["rustkvm.local", "192.168.1.6"]);
    let after = store.self_signed(&with_address, now()).await.unwrap();
    assert_ne!(before, after);
    assert!(!after.needs_renewal(&with_address, now()));
}

#[test]
fn renewal_depends_on_expiry_but_not_on_a_clock_in_the_past() {
    let names = names(&["rustkvm.local"]);
    let identity = Identity::self_signed(&names, now()).unwrap();
    assert!(!identity.needs_renewal(&names, now() + TimeDelta::days(700)));
    assert!(identity.needs_renewal(&names, now() + TimeDelta::days(800)));
    assert!(!identity.needs_renewal(&names, DateTime::UNIX_EPOCH));
}

#[tokio::test]
async fn self_signed_certificate_works_without_a_writable_store() {
    let store = IdentityStore::new("/proc/rustkvm-no-such-dir");
    assert!(store.self_signed(&names(&["rustkvm.local"]), now()).await.is_ok());
}

#[tokio::test]
async fn custom_certificate_is_checked_and_stored() {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(names(&["kvm.example.com"]))
        .unwrap()
        .self_signed(&key)
        .unwrap()
        .pem();

    let dir = tempfile::tempdir().unwrap();
    let store = IdentityStore::new(dir.path());
    assert!(store.custom().await.is_err());
    let identity = Identity::from_pem(format!("{cert}{}", key.serialize_pem())).unwrap();
    store.save_custom(&identity).await.unwrap();
    assert_eq!(store.custom().await.unwrap(), identity);
    store.remove_custom().await.unwrap();
    store.remove_custom().await.unwrap();
    assert!(store.custom().await.is_err());

    let error = |pem: String| Identity::from_pem(pem).unwrap_err().to_string();
    assert!(error(format!("{cert}{}", key_pair_pem())).contains("does not belong"));
    assert!(error(key.serialize_pem()).contains("no certificate"));
    assert!(error(cert).contains("private key"));
}

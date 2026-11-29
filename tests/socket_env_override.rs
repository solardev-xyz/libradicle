//! The embedded node must honor `RAD_SOCKET` so hosts whose profile
//! home lives at a long path (iOS/simulator sandboxes) can redirect the
//! control socket somewhere short. A home long enough to blow SUN_LEN
//! on its own proves the override is actually what gets bound.

mod common;

use libradicle::Options;

#[test]
fn rad_socket_env_redirects_control_socket_away_from_long_home() {
    // ~150 bytes — over the ~104-byte sun_path cap if the socket were
    // derived from the home.
    let home = format!("/tmp/radsock-{}-{}", std::process::id(), "x".repeat(120));
    let socket = format!("/tmp/radsock-{}.sock", std::process::id());
    std::env::set_var("RAD_SOCKET", &socket);

    let node = common::start(Options {
        home: home.clone().into(),
        alias: "sock-test".into(),
        listen: vec![],
        control_socket: true,
        routing: Some(common::routing()),
        seeding_policy: None,
        inventory: None,
        // A fresh profile's default configuration would dial Radicle's
        // bootstrap nodes: this node reaches no one.
        isolated: true,
        repositories: None,
    })
    .expect("start must bind the control socket at RAD_SOCKET, not under home");
    node.shutdown().expect("clean shutdown");

    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_dir_all(&home);
}

use gnostr_pool_ffi::{self, Node};
use std::thread;
use std::time::Duration;

fn main() {
    if std::env::args()
        .skip(1)
        .any(|a| a == "-V" || a == "--version")
    {
        println!(
            "{} {} ({})",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_PKG_VERSION"),
            env!("BUILD_GIT_HASH")
        );
        return;
    }
    println!("Kubo version: {}", gnostr_pool_ffi::version());
    let dir = std::env::temp_dir().join("kubo-rust-web");
    let _ = std::fs::remove_dir_all(&dir);
    let repo = dir.to_string_lossy().to_string();
    if let Err(e) = gnostr_pool_ffi::init_repo(&repo) {
        eprintln!("init failed: {}", e);
        return;
    }
    match Node::start(&repo, true) {
        Ok(node) => {
            println!("peer id: {:?}", node.peer_id());
            match node.start_api("/ip4/127.0.0.1/tcp/0") {
                Some(url) => {
                    let parts: Vec<&str> = url.split('/').collect();
                    let mut host = "127.0.0.1";
                    let mut port = "5001";
                    let mut i = 0;
                    while i < parts.len() {
                        if parts[i] == "ip4" && i + 1 < parts.len() {
                            host = parts[i + 1];
                        }
                        if parts[i] == "tcp" && i + 1 < parts.len() {
                            port = parts[i + 1];
                        }
                        i += 1;
                    }
                    println!("WebUI: http://{}:{}/webui", host, port);
                    println!("Press Ctrl-C to stop.");
                    loop {
                        thread::sleep(Duration::from_secs(1));
                    }
                }
                None => eprintln!(
                    "start_api failed: {:?}",
                    gnostr_pool_ffi::last_error()
                ),
            }
        }
        Err(e) => eprintln!("node start failed: {}", e),
    }
}

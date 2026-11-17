use gnostr_pool_ffi::{self, Node};
use std::fs;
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

    // 1. Set up temp repository path
    let dir = std::env::temp_dir().join("kubo-rust-web");
    let _ = fs::remove_dir_all(&dir);
    let repo = dir.to_string_lossy().to_string();

    if let Err(e) = gnostr_pool_ffi::init_repo(&repo) {
        eprintln!("init failed: {}", e);
        return;
    }

    // 2. Create a custom static assets directory for our mining pool dashboard
    let static_dir = std::env::temp_dir().join("mining-pool-dashboard");
    let _ = fs::create_dir_all(&static_dir);

    // Write a custom index.html for your pool dashboard
    let html_content = r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="UTF-8">
    <title>gnostr-pool Dashboard</title>
    <style>
        body { font-family: monospace; background: #121212; color: #00ff66; padding: 40px; }
        h1 { border-bottom: 1px solid #00ff66; padding-bottom: 10px; }
        .card { border: 1px solid #333; padding: 20px; margin-top: 20px; background: #1a1a1a; }
    </style>
</head>
<body>
    <h1>⚡ Decentralized Bitcoin Mining Pool</h1>
    <div class="card">
        <p>Status: <span style="color: #00ccff;">ONLINE (IPFS/Libp2p Connected)</span></p>
        <p>Block Template Propagation: Active via Merkle DAGs</p>
        <p>Share Distribution: Active via IPFS PubSub</p>
    </div>
</body>
</html>"#;

    fs::write(static_dir.join("index.html"), html_content)
        .expect("failed to write custom index.html");

    // 3. Start the node
    match Node::start(&repo, true) {
        Ok(node) => {
            println!("peer id: {:?}", node.peer_id());

            // 4. Mount our custom static directory before starting the gateway/api
            let mount_path = static_dir.to_string_lossy().to_string();
            if node.add_static("/pool", &mount_path) {
                println!("Mounted custom static directory at prefix: /pool");
            } else {
                eprintln!("Warning: Failed to mount custom static assets");
            }

            // 5. Start API server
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
                    println!("Default WebUI: http://{}:{}/webui", host, port);
                    println!(
                        "Custom Pool Dashboard: http://{}:{}/pool/",
                        host, port
                    );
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

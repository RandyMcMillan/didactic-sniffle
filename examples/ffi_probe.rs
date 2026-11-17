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
    let p = std::env::args().nth(1).unwrap();
    eprintln!("starting node on {p}");
    match gnostr_pool_ffi::Node::start(&p, true) {
        Ok(n) => {
            println!("node up, peer {:?}", n.peer_id());
            println!("api: {:?}", n.start_api("/ip4/127.0.0.1/tcp/5198"));
            n.stop();
            println!("stopped cleanly");
        }
        Err(e) => println!("node start err: {e}"),
    }
}

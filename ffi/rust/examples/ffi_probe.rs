//! Minimal FFI probe: version, repo init, node start, API bind.
fn main() {
    println!("version: {}", gnostr_pool::version());
    let dir = std::env::temp_dir()
        .join(format!("ffi-probe-{}", std::process::id()));
    let p = dir.to_string_lossy().to_string();
    println!("init_repo({p}): {:?}", gnostr_pool::init_repo(&p));
    match gnostr_pool::Node::start(&p, true) {
        Ok(n) => {
            println!("node up, peer {:?}", n.peer_id());
            println!("api: {:?}", n.start_api("/ip4/127.0.0.1/tcp/5199"));
            n.stop();
            println!("stopped cleanly");
        }
        Err(e) => println!("node start err: {e}"),
    }
}

//! Emit the Lean 4 verification module for the weeble-anchor spec
//! (`gnostr_pool_ffi::weeble_spec`) on stdout. `scripts/verify-spec.sh`
//! redirects this into `spec/lean/GnostrWeeble.lean`, diffs it against
//! the checked-in copy, and runs `lean` on it when a toolchain is
//! installed.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => print!(
            "{}",
            gnostr_pool_ffi::weeble_spec::emit_weeble_lean()
        ),
        Some("-V") | Some("--version") => {
            println!(
                "gnostr-weeble-spec-emit {} ({})",
                env!("CARGO_PKG_VERSION"),
                env!("BUILD_GIT_HASH")
            );
        }
        Some("-h") | Some("--help") => {
            println!(
                "gnostr-weeble-spec-emit — print the Lean 4 weeble-anchor \
                 verification module on stdout\n\n\
                 USAGE:\n    gnostr-weeble-spec-emit\n\n\
                 OPTIONS:\n    -h, --help       Print this help\n    \
                 -V, --version    Print version and build hash"
            );
        }
        Some(other) => {
            eprintln!(
                "gnostr-weeble-spec-emit: unknown argument {other:?}"
            );
            std::process::exit(2);
        }
    }
}

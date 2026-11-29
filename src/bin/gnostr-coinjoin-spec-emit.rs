//! Emit the Lean 4 verification module for the CoinJoin
//! decentralization spec (`gnostr_pool_ffi::coinjoin_spec`) on stdout.
//! `scripts/verify-spec.sh` redirects this into
//! `spec/lean/GnostrCoinjoin.lean`, diffs it against the checked-in
//! copy, and runs `lean` on it when a toolchain is installed.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => print!(
            "{}",
            gnostr_pool_ffi::coinjoin_spec::emit_coinjoin_lean()
        ),
        Some("-V") | Some("--version") => {
            println!(
                "gnostr-coinjoin-spec-emit {} ({})",
                env!("CARGO_PKG_VERSION"),
                env!("BUILD_GIT_HASH")
            );
        }
        Some("-h") | Some("--help") => {
            println!(
                "gnostr-coinjoin-spec-emit — print the Lean 4 CoinJoin \
                 decentralization module on stdout\n\n\
                 USAGE:\n    gnostr-coinjoin-spec-emit\n\n\
                 OPTIONS:\n    -h, --help       Print this help\n    \
                 -V, --version    Print version and build hash"
            );
        }
        Some(other) => {
            eprintln!(
                "gnostr-coinjoin-spec-emit: unknown argument {other:?}"
            );
            std::process::exit(2);
        }
    }
}

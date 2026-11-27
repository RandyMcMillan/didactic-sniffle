//! Emit the Lean 4 verification module for the coinbase split spec
//! (`pleblottery::coinbase_spec`) on stdout. `scripts/verify-spec.sh`
//! redirects this into `spec/lean/GnostrCoinbase.lean`, diffs it against
//! the checked-in copy, and runs `lean` on it when a toolchain is
//! installed.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => print!("{}", pleblottery::coinbase_spec::emit_coinbase_lean()),
        Some("-V") | Some("--version") => {
            println!(
                "gnostr-spec-emit {} ({})",
                env!("CARGO_PKG_VERSION"),
                env!("BUILD_GIT_HASH")
            );
        }
        Some("-h") | Some("--help") => {
            println!(
                "gnostr-spec-emit — print the Lean 4 coinbase-split \
                 verification module on stdout\n\n\
                 USAGE:\n    gnostr-spec-emit\n\n\
                 OPTIONS:\n    -h, --help       Print this help\n    \
                 -V, --version    Print version and build hash"
            );
        }
        Some(other) => {
            eprintln!("gnostr-spec-emit: unknown argument {other:?}");
            std::process::exit(2);
        }
    }
}

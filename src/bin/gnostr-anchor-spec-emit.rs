//! Emit the Lean 4 verification module for the audit-anchor determinism
//! spec (`gnostr_pool_ffi::jobs::anchor_spec`) on stdout.
//! `scripts/verify-spec.sh` redirects this into
//! `spec/lean/GnostrAnchor.lean`, diffs it against the checked-in copy,
//! and runs `lean` on it when a toolchain is installed.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => print!(
            "{}",
            gnostr_pool_ffi::jobs::anchor_spec::emit_anchor_lean()
        ),
        Some("-V") | Some("--version") => {
            println!(
                "gnostr-anchor-spec-emit {} ({})",
                env!("CARGO_PKG_VERSION"),
                env!("BUILD_GIT_HASH")
            );
        }
        Some("-h") | Some("--help") => {
            println!(
                "gnostr-anchor-spec-emit — print the Lean 4 audit-anchor \
                 determinism verification module on stdout\n\n\
                 USAGE:\n    gnostr-anchor-spec-emit\n\n\
                 OPTIONS:\n    -h, --help       Print this help\n    \
                 -V, --version    Print version and build hash"
            );
        }
        Some(other) => {
            eprintln!(
                "gnostr-anchor-spec-emit: unknown argument {other:?}"
            );
            std::process::exit(2);
        }
    }
}

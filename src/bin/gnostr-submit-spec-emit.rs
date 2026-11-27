//! Emit the Lean 4 verification module for the submission retry-policy
//! spec (`gnostr_pool_ffi::jobs::submit_spec`) on stdout.
//! `scripts/verify-spec.sh` redirects this into
//! `spec/lean/GnostrSubmit.lean`, diffs it against the checked-in copy,
//! and runs `lean` on it when a toolchain is installed.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => print!(
            "{}",
            gnostr_pool_ffi::jobs::submit_spec::emit_submit_lean()
        ),
        Some("-V") | Some("--version") => {
            println!(
                "gnostr-submit-spec-emit {} ({})",
                env!("CARGO_PKG_VERSION"),
                env!("BUILD_GIT_HASH")
            );
        }
        Some("-h") | Some("--help") => {
            println!(
                "gnostr-submit-spec-emit — print the Lean 4 submission \
                 retry-policy verification module on stdout\n\n\
                 USAGE:\n    gnostr-submit-spec-emit\n\n\
                 OPTIONS:\n    -h, --help       Print this help\n    \
                 -V, --version    Print version and build hash"
            );
        }
        Some(other) => {
            eprintln!(
                "gnostr-submit-spec-emit: unknown argument {other:?}"
            );
            std::process::exit(2);
        }
    }
}

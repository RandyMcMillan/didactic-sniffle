use std::env;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    emit_build_stamp();
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"),
    );
    let ffi_dir = manifest_dir.join("./ipfs/ffi");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let target = env::var("TARGET").expect("TARGET not set");
    let host = env::var("HOST").expect("HOST not set");

    // Cross-compilation: allow same-family builds, bail out early for
    // unsupported host/target pairs with a clear message.
    let host_parts: Vec<&str> = host.split('-').collect();
    let target_parts: Vec<&str> = target.split('-').collect();
    let host_os = host_parts.get(2).copied().unwrap_or("unknown");
    let target_os = target_parts.get(2).copied().unwrap_or("unknown");
    let host_vendor = host_parts.get(1).copied().unwrap_or("unknown");
    let target_vendor = target_parts.get(1).copied().unwrap_or("unknown");

    let both_darwin = host_vendor == "apple" && target_vendor == "apple";
    let both_linux = host_os == "linux" && target_os == "linux";
    let both_windows = host_os == "windows" && target_os == "windows";

    if target != host && !both_darwin && !both_linux && !both_windows {
        panic!(
            "kubo-ffi build script does not support cross-compilation \
             for this target/host pair. TARGET ({}) != HOST ({}). \
             To cross-compile, set up a C cross-toolchain and \
             manually compile ipfs/ffi/ with CGO_ENABLED=1.",
            target, host
        );
    }

    // Find Go binary.
    let go = env::var("GO").unwrap_or_else(|_| "go".to_string());
    match Command::new(&go).args(["version"]).output() {
        Ok(output) if output.status.success() => {}
        Ok(_) => panic!(
            "`go version` failed. Make sure Go is installed and in PATH."
        ),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            panic!(
                "Go toolchain not found: set GO or add `go` to PATH. \
                 Kubo requires Go >= 1.21."
            );
        }
        Err(err) => panic!("failed to run `go version` with `{go}`: {err}"),
    }

    // Pin GOTOOLCHAIN to the Go version declared in go.mod so that the
    // build is reproducible even when the host has a newer Go installed.
    let go_mod_text = std::fs::read_to_string(ffi_dir.join("go.mod"))
        .expect("failed to read go.mod");
    let toolchain = go_mod_text
        .lines()
        .find_map(|line| {
            line.strip_prefix("go ")
                .map(|ver| format!("go{}", ver.trim()))
        })
        .expect("no 'go' directive found in go.mod");

    // Map Rust target to Go os/arch.
    let (goos, goarch) = parse_target(&target);

    // Go's c-archive naming depends on the platform toolchain.
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env_kind = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let (archive_name, _header_name) = if os == "windows" && env_kind == "msvc"
    {
        ("kubo_ffi.lib", "kubo_ffi.h")
    } else {
        ("libkubo_ffi.a", "kubo_ffi.h")
    };
    let archive = out_dir.join(archive_name);

    // Only rebuild when Go sources change.
    for src in &[
        "kubo.go",
        "libp2p.go",
        "git.go",
        "nostr.go",
        "error.go",
        "command.go",
        "pubsub.go",
        "dag.go",
        "main.go",
    ] {
        println!("cargo:rerun-if-changed={}", ffi_dir.join(src).display());
    }
    // The fork's patches live in the vendored kubo tree (core/commands,
    // core/node/libp2p, …) — a change there must also rebuild the
    // archive, or the fix silently never ships (observed: a
    // core/node/libp2p/pubsub.go change left a 0.78s no-op build).
    // Directory watch is recursive; core/ holds no build outputs, so no
    // rebuild loop (the archive lands in ffi/, watched per-file above).
    println!(
        "cargo:rerun-if-changed={}",
        ffi_dir.join("../core").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        ffi_dir.join("go.mod").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        ffi_dir.join("go.sum").display()
    );

    let mut go_build = Command::new(&go);
    go_build
        .current_dir(&ffi_dir)
        .env("CGO_ENABLED", "1")
        .env("GOOS", goos)
        .env("GOARCH", goarch)
        .env("GOTOOLCHAIN", &toolchain)
        .args([
            "build",
            "-buildmode=c-archive",
            "-o",
            archive.to_str().unwrap(),
            ".",
        ]);

    // Prevent Apple deployment-target env vars from leaking into the Go build.
    go_build.env_remove("IPHONEOS_DEPLOYMENT_TARGET");
    go_build.env_remove("MACOSX_DEPLOYMENT_TARGET");

    // When cross-compiling for Apple platforms, the Go toolchain needs an
    // Apple-specific C cross-compiler.
    if let Some((sdk, cc, cxx)) = apple_compiler(&target) {
        go_build.env("CC", &cc).env("CXX", &cxx).env("SDKROOT", sdk);

        let deployment_target = env::var("IPHONEOS_DEPLOYMENT_TARGET")
            .or_else(|_| env::var("MACOSX_DEPLOYMENT_TARGET"))
            .unwrap_or_else(|_| "14.0".to_string());
        go_build.env("IPHONEOS_DEPLOYMENT_TARGET", &deployment_target);
    }

    let status = go_build.status().expect("failed to run go");
    assert!(status.success(), "go build of ffi failed");

    // Pool wire identity for the orchestrator binary (src/main.rs): the same
    // GNOSTR_POOL_* vars the pool-bridge crate's own build.rs emits from
    // gnostr-pool/Cargo.toml. The binary cannot depend on pool-bridge (that
    // crate depends back on this lib), so both build scripts read the same
    // metadata file — the single source of truth.
    emit_pool_identity(&manifest_dir);

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=kubo_ffi");

    if cfg!(target_os = "macos") {
        println!("cargo:rustc-link-lib=framework=Security");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");
        println!("cargo:rustc-link-lib=resolv");
    }
    println!("cargo:rustc-link-lib=pthread");
    println!("cargo:rustc-link-lib=dylib=dl");
}

fn parse_target(target: &str) -> (&str, &str) {
    let parts: Vec<&str> = target.split('-').collect();
    let arch = parts[0];

    let os = if parts.len() >= 3
        && parts[1] == "apple"
        && parts[2].starts_with("ios")
    {
        "ios"
    } else {
        parts.get(2).copied().unwrap_or("unknown")
    };

    let goarch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "i686" => "386",
        "arm" => "arm",
        "armv7" => "arm",
        "riscv64" => "riscv64",
        "wasm32" => panic!("wasm32 is not supported by CGO"),
        _ => arch,
    };

    (os, goarch)
}

fn apple_compiler(target: &str) -> Option<(String, String, String)> {
    if std::env::consts::OS != "macos" {
        return None;
    }

    let parts: Vec<&str> = target.split('-').collect();
    if parts.len() < 3 || parts[1] != "apple" {
        return None;
    }

    let arch = parts[0];
    let os = parts[2];
    let variant = parts.get(3).copied();

    let (sdk, target_flag): (&str, &str) = match (arch, os, variant) {
        ("aarch64", "ios", None) => ("iphoneos", "-target arm64-apple-ios"),
        ("x86_64", "ios", None) => {
            ("iphonesimulator", "-target x86_64-apple-ios-simulator")
        }
        ("aarch64", "ios", Some("sim")) => {
            ("iphonesimulator", "-target arm64-apple-ios-simulator")
        }
        ("aarch64", "ios", Some("macabi")) => {
            ("macosx", "-target arm64-apple-ios-macabi")
        }
        ("x86_64", "ios", Some("macabi")) => {
            ("macosx", "-target x86_64-apple-ios-macabi")
        }
        (_, "darwin", _) => return None,
        _ => return None,
    };

    let cc = format!("xcrun -sdk {} clang {}", sdk, target_flag)
        .trim()
        .to_string();
    let cxx = format!("xcrun -sdk {} clang++ {}", sdk, target_flag)
        .trim()
        .to_string();

    Some((sdk.to_string(), cc, cxx))
}

/// Emits the pool's wire identity as GNOSTR_POOL_* env vars for src/main.rs,
/// derived from gnostr-pool/Cargo.toml ([package] name and
/// [package.metadata.pool] protocol) — the same derivation the pool-bridge
/// crate's own build.rs performs, so both sides read one source of truth.
fn emit_pool_identity(manifest_dir: &std::path::Path) {
    let toml_path = manifest_dir.join("gnostr-pool").join("Cargo.toml");
    let toml = std::fs::read_to_string(&toml_path)
        .expect("read gnostr-pool/Cargo.toml");
    println!("cargo:rerun-if-changed={}", toml_path.display());

    // Minimal scan for the two keys; no TOML parser dependency.
    let mut name = String::from("gnostr-pool");
    let mut protocol = String::from("v1");
    let mut section = "";
    for line in toml.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = if line == "[package]" {
                "package"
            } else if line == "[package.metadata.pool]" {
                "pool"
            } else {
                ""
            };
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim().trim_matches('"');
        if v.is_empty() {
            continue;
        }
        match (section, k.trim()) {
            ("package", "name") => name = v.to_string(),
            ("pool", "protocol") => protocol = v.to_string(),
            _ => {}
        }
    }

    let agent = format!("{}/{}", name.replace('-', "/"), protocol);
    println!("cargo:rustc-env=GNOSTR_POOL_PROTOCOL={protocol}");
    println!("cargo:rustc-env=GNOSTR_POOL_AGENT_SUFFIX={agent}");
    println!("cargo:rustc-env=GNOSTR_POOL_PROTO_ID={name}/{protocol}");
    for kind in [
        "shares",
        "templates",
        "blocks",
        "control",
        "mempool",
        "hashrate",
    ] {
        println!(
            "cargo:rustc-env=GNOSTR_POOL_TOPIC_{}={name}/{kind}/{protocol}",
            kind.to_uppercase()
        );
    }
}

/// Build provenance: emit BUILD_GIT_HASH (short HEAD hash, `unknown` outside
/// a git checkout) and BUILD_NAME (`{name}@{version} ({hash})`) so every
/// binary can stamp -V/--version with the commit it was built from. Honors
/// BUILD_GIT_COMMIT_ID for `git archive` tarballs. Never fails the build.
fn emit_build_stamp() {
    rerun_if_git_moves();
    let hash = build_git_hash();
    println!("cargo:rerun-if-env-changed=BUILD_GIT_COMMIT_ID");
    println!("cargo:rustc-env=BUILD_GIT_HASH={hash}");
    println!(
        "cargo:rustc-env=BUILD_NAME={}@{} ({hash})",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    );
}

/// Short HEAD hash; `unknown` when git is unavailable.
fn build_git_hash() -> String {
    if let Ok(commit) = std::env::var("BUILD_GIT_COMMIT_ID") {
        return commit.chars().take(7).collect();
    }
    let Ok(out) = std::process::Command::new("git")
        .args(["rev-parse", "--short=7", "--verify", "HEAD"])
        .output()
    else {
        return "unknown".into();
    };
    if !out.status.success() {
        return "unknown".into();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(str::to_string)
        .unwrap_or_else(|| "unknown".into())
}

/// Ask cargo to re-run this script when the checkout advances to a new commit
/// (HEAD move or branch update), so BUILD_GIT_HASH tracks the current commit.
/// No-op outside a git checkout (e.g. `git archive` tarballs).
fn rerun_if_git_moves() {
    let Ok(manifest) = std::env::var("CARGO_MANIFEST_DIR") else {
        return;
    };
    let mut dir = std::path::PathBuf::from(manifest);
    loop {
        let git = dir.join(".git");
        if git.is_dir() {
            println!("cargo:rerun-if-changed={}", git.join("HEAD").display());
            println!(
                "cargo:rerun-if-changed={}",
                git.join("refs/heads").display()
            );
            return;
        }
        if !dir.pop() {
            return;
        }
    }
}

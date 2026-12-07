//! `cargo xtask c-test`: builds the C API's static library in release,
//! compiles `crates/pnj2k-capi/ctest/pnj2k_test.c` against it with the
//! platform's compiler, as C and again as C++, warnings as errors, and runs
//! each on a tiny codestream it writes. It also checks that the
//! program calls every function the header declares.
//!
//! `cargo +nightly xtask c-test --asan` builds the library, with the
//! standard library, and the program with AddressSanitizer, so that a
//! bad read or write on either side of the boundary, and on gcc and
//! clang a leak, fails the run.
//!
//! `cargo xtask c-test --mimalloc` builds the library with its `mimalloc`
//! feature, so that the program runs on a library whose own memory comes
//! from that allocator.

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What the test program is compiled as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Language {
    C,
    Cpp,
}

pub(crate) fn run(root: &Path, asan: bool, mimalloc: bool) -> Result<(), String> {
    let crate_dir = root.join("crates").join("pnj2k-capi");
    let source = crate_dir.join("ctest").join("pnj2k_test.c");
    let header = crate_dir.join("include").join("pnj2k.h");
    every_function_called(&header, &source)?;

    let host = host_triple()?;
    let msvc = host.ends_with("-msvc");
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(&cargo);
    command
        .current_dir(root)
        .args(["rustc", "--release", "--package", "pnj2k-capi", "--lib"]);
    if mimalloc {
        command.args(["--features", "mimalloc"]);
    }
    let mut release = target_dir(root);
    if asan {
        // rustc links no crate built with a sanitizer to one built without,
        // so the standard library is built with it too. Naming the target
        // keeps RUSTFLAGS off the build scripts, and the library apart; line
        // tables let a report name pnj2k's lines.
        let mut flags = env::var("RUSTFLAGS").unwrap_or_default();
        flags.push_str(" -Zsanitizer=address -Cdebuginfo=line-tables-only");
        command
            .args(["-Zbuild-std", "--target", &host])
            .env("RUSTFLAGS", flags.trim_start());
        release.push(&host);
    }
    release.push("release");
    let native = build_listing_libs(&mut command)?;

    let library = release.join(if msvc {
        "pnj2k_capi.lib"
    } else {
        "libpnj2k_capi.a"
    });
    if !library.is_file() {
        return Err(format!("{} was not built", library.display()));
    }
    let out = target_dir(root).join(match (asan, mimalloc) {
        (true, _) => "ctest-asan",
        (false, true) => "ctest-mimalloc",
        (false, false) => "ctest",
    });
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let sample = out.join("tiny.j2c");
    fs::write(&sample, tiny_codestream()).map_err(|e| format!("{}: {e}", sample.display()))?;
    let build = Build {
        host: &host,
        include: &crate_dir.join("include"),
        source: &source,
        library: &library,
        native: &native,
        asan,
    };

    let runtime_path = if asan && msvc {
        Some(asan_runtime_path(&host)?)
    } else {
        None
    };
    for language in [Language::C, Language::Cpp] {
        let exe = build.compile(language, &out)?;
        let mut run = Command::new(&exe);
        run.arg(&sample);
        if let Some(path) = &runtime_path {
            run.env("PATH", path);
        }
        let status = run
            .status()
            .map_err(|e| format!("{}: {e}", exe.display()))?;
        if !status.success() {
            return Err(format!("{}: {status}", exe.display()));
        }
    }
    Ok(())
}

/// What every compile of the test program shares.
struct Build<'a> {
    host: &'a str,
    include: &'a Path,
    source: &'a Path,
    library: &'a Path,
    /// The system libraries the static library needs.
    native: &'a [String],
    /// Whether the program is built with AddressSanitizer.
    asan: bool,
}

impl Build<'_> {
    /// Compiles the test program as `language` into a directory of its own
    /// under `out`, and gives the executable's path.
    fn compile(&self, language: Language, out: &Path) -> Result<PathBuf, String> {
        let dir = out.join(match language {
            Language::C => "c",
            Language::Cpp => "cpp",
        });
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let msvc = self.host.ends_with("-msvc");
        let exe = dir.join(if msvc { "pnj2k_test.exe" } else { "pnj2k_test" });
        let compiler = cc::Build::new()
            .cargo_metadata(false)
            .cargo_warnings(false)
            .cpp(language == Language::Cpp)
            .target(self.host)
            .host(self.host)
            .opt_level(0)
            // AddressSanitizer's reports name lines from the debug information.
            .debug(self.asan)
            .out_dir(&dir)
            .include(self.include)
            .define("_CRT_SECURE_NO_WARNINGS", None)
            .warnings(true)
            .extra_warnings(true)
            .warnings_into_errors(true)
            .try_get_compiler()
            .map_err(|e| format!("no {language:?} compiler: {e}"))?;
        let mut cmd = compiler.to_command();
        if compiler.is_like_msvc() {
            if language == Language::Cpp {
                cmd.arg("/TP");
            }
            if self.asan {
                cmd.arg("/fsanitize=address");
            }
            cmd.arg(self.source)
                .arg(format!("/Fe{}", exe.display()))
                .arg(format!("/Fo{}\\", dir.display()))
                .arg("/link")
                .arg(self.library)
                .args(self.native);
        } else {
            if self.asan {
                cmd.args(["-fsanitize=address", "-fno-omit-frame-pointer"]);
            }
            match language {
                Language::C => cmd.arg("-std=c99").arg(self.source),
                // The source keeps its `.c` name, so the language is named
                // for it alone, not for the libraries after it.
                Language::Cpp => cmd
                    .args(["-std=c++11", "-x", "c++"])
                    .arg(self.source)
                    .args(["-x", "none"]),
            };
            cmd.arg("-o").arg(&exe).arg(self.library).args(self.native);
        }
        let status = cmd
            .status()
            .map_err(|e| format!("{language:?} compiler: {e}"))?;
        if !status.success() {
            return Err(format!(
                "compiling {} as {language:?}: {status}",
                self.source.display()
            ));
        }
        Ok(exe)
    }
}

/// Fails unless every function `header` declares is called in `source`.
fn every_function_called(header: &Path, source: &Path) -> Result<(), String> {
    let header = fs::read_to_string(header).map_err(|e| format!("{}: {e}", header.display()))?;
    let source = fs::read_to_string(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let declarations = code_only(&header);
    let declared: BTreeSet<&str> = called(&declarations)
        .into_iter()
        .filter(|name| name.starts_with("pnj2k_"))
        .collect();
    if declared.len() < 30 {
        return Err(format!(
            "only {} functions found in the header",
            declared.len()
        ));
    }
    let code = code_only(&source);
    let calls = called(&code);
    let missing: Vec<&str> = declared.difference(&calls).copied().collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the C test program does not call {}",
            missing.join(", ")
        ))
    }
}

/// C source with its comments, string literals and character literals
/// each replaced by a space, so that only code is left.
fn code_only(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                out.push(' ');
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '"' | '\'' => {
                while let Some(c2) = chars.next() {
                    match c2 {
                        '\\' => {
                            chars.next();
                        }
                        _ if c2 == c => break,
                        _ => {}
                    }
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

/// The identifiers in `code` that a `(` follows, across any whitespace:
/// calls, and in a header, declarations.
fn called(code: &str) -> BTreeSet<&str> {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let bytes = code.as_bytes();
    let mut names = BTreeSet::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = char::from(bytes[i]);
        if !(c.is_ascii_alphabetic() || c == '_') {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && ident(char::from(bytes[i])) {
            i += 1;
        }
        let name = &code[start..i];
        let rest = code[i..].trim_start();
        if rest.starts_with('(') {
            names.insert(name);
        }
    }
    names
}

/// `PATH` with MSVC's AddressSanitizer runtime on it: a DLL beside its
/// compiler, which every binary built with the sanitizer loads, and on
/// Windows every fuzz binary.
pub(crate) fn asan_runtime_path(host: &str) -> Result<OsString, String> {
    let cl = cc::windows_registry::find_tool(host, "cl.exe")
        .ok_or_else(|| "no cl.exe, whose directory holds ASan's runtime".to_owned())?;
    let current = env::var_os("PATH").unwrap_or_default();
    let dirs = cl.path().parent().map(Path::to_path_buf).into_iter();
    let dirs = dirs.chain(env::split_paths(&current));
    env::join_paths(dirs).map_err(|e| format!("PATH: {e}"))
}

pub(crate) fn host_triple() -> Result<String, String> {
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let out = Command::new(rustc)
        .arg("-vV")
        .output()
        .map_err(|e| format!("rustc: {e}"))?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
        .ok_or_else(|| "rustc -vV names no host".to_owned())
}

/// The workspace's target directory as Cargo resolves it: from
/// `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR` or a config file's
/// `build.target-dir`, else `target` in the workspace. It is read from
/// `cargo metadata`, and from `CARGO_TARGET_DIR` alone where that cannot
/// run.
pub(crate) fn target_dir(root: &Path) -> PathBuf {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    Command::new(cargo)
        .current_dir(root)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| json_string(&String::from_utf8_lossy(&out.stdout), "target_directory"))
        .map_or_else(
            || env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from),
            PathBuf::from,
        )
}

/// The first string value of `key` in `json`, unescaped: enough for the
/// paths `cargo metadata` writes.
fn json_string(json: &str, key: &str) -> Option<String> {
    let field = format!("\"{key}\":\"");
    let start = json.find(&field)? + field.len();
    let mut out = String::new();
    let mut chars = json[start..].chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                escaped => out.push(escaped),
            },
            c => out.push(c),
        }
    }
    None
}

/// Runs `build`, a `cargo rustc` of the C API's library, and gives the
/// system libraries its static library needs, as rustc lists them for it:
/// the standard library's, and with the `mimalloc` feature that
/// allocator's too. Everything else cargo prints is passed on.
///
/// The build prints no colour, whatever `CARGO_TERM_COLOR` says, as in CI:
/// rustc's note would end in a reset sequence that stays on the last
/// library, `-lc\x1b[0m`, which no linker finds.
fn build_listing_libs(build: &mut Command) -> Result<Vec<String>, String> {
    let mut child = build
        .args(["--color=never", "--", "--print=native-static-libs"])
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cargo: {e}"))?;
    let mut native = None;
    if let Some(stderr) = child.stderr.take() {
        for line in BufReader::new(stderr).lines() {
            let line = line.map_err(|e| format!("cargo: {e}"))?;
            if let Some((_, libs)) = line.split_once("native-static-libs: ") {
                native = Some(libs.split_whitespace().map(str::to_owned).collect());
            } else if !line.contains("native artifacts when linking against this static library") {
                // All but the note that introduces the list.
                eprintln!("{line}");
            }
        }
    }
    let status = child.wait().map_err(|e| format!("cargo: {e}"))?;
    if !status.success() {
        return Err(format!("cargo rustc: {status}"));
    }
    native.ok_or_else(|| "rustc listed no native libraries for the static library".to_owned())
}

#[path = "../../crates/pnj2k-capi/ctest/tiny.rs"]
mod tiny;

/// The C program's codestream: an 8x8 greyscale image whose packets are
/// all empty, so that it decodes to mid-grey, with no comment.
fn tiny_codestream() -> Vec<u8> {
    tiny::tiny_codestream(1, None)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    /// A function named only in a comment, or in another name, is not
    /// called.
    #[test]
    fn a_function_named_but_not_called_is_missing() {
        let dir = env::temp_dir().join(format!("pnj2k-xtask-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let header = dir.join("pnj2k.h");
        let source = dir.join("test.c");
        let names: Vec<String> = (0..32).map(|i| format!("pnj2k_f{i}")).collect();
        let mut declarations = String::new();
        for n in &names {
            writeln!(declarations, "void {n}(void);").unwrap();
        }
        fs::write(&header, declarations).unwrap();
        let mut calls = String::new();
        for n in &names[..30] {
            writeln!(calls, "{n}();").unwrap();
        }
        calls.push_str("/* pnj2k_f30() */\nmy_pnj2k_f31();\n");
        fs::write(&source, calls).unwrap();
        let result = every_function_called(&header, &source);
        fs::remove_dir_all(&dir).unwrap();
        let message = result.unwrap_err();
        assert!(message.ends_with("pnj2k_f30, pnj2k_f31"), "{message}");
    }

    /// Only calls in code count: not a name in a comment or a string, nor
    /// one that merely ends in a function's name.
    #[test]
    fn only_calls_in_code_count() {
        let source = concat!(
            "pnj2k_a(x); /* pnj2k_b(1) */ // pnj2k_c(2)\n",
            "puts(\"pnj2k_d(3)\"); c = '('; my_pnj2k_e(4);\n",
            "pnj2k_f (5); pnj2k_g; /* a * / b */ pnj2k_h\n(6);\n",
            "s = \"\\\" pnj2k_i(\";\n",
        );
        let code = code_only(source);
        let calls: Vec<&str> = called(&code)
            .into_iter()
            .filter(|n| n.starts_with("pnj2k_"))
            .collect();
        assert_eq!(calls, ["pnj2k_a", "pnj2k_f", "pnj2k_h"]);
    }

    /// A header's declarations are found; its function pointer typedefs
    /// and the names in its comments are not.
    #[test]
    fn declarations_are_found() {
        let header = concat!(
            "/** Frees with pnj2k_image_free(). */\n",
            "typedef void (*pnj2k_free_fn)(void *user);\n",
            "pnj2k_status pnj2k_probe(const uint8_t *data,\n",
            "                         size_t len);\n",
            "void pnj2k_decoder_free(struct pnj2k_decoder *dec);\n",
        );
        let code = code_only(header);
        let declared: Vec<&str> = called(&code)
            .into_iter()
            .filter(|n| n.starts_with("pnj2k_"))
            .collect();
        assert_eq!(declared, ["pnj2k_decoder_free", "pnj2k_probe"]);
    }
}

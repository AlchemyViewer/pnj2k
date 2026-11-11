//! A reference decoder or encoder run as a command-line tool.
//!
//! The command line is a template held in an environment variable, split on
//! whitespace, with double quotes around any argument holding spaces. Four
//! placeholders are replaced in each argument:
//!
//! | Placeholder | Replaced by |
//! |---|---|
//! | `{in}` | the file to decode |
//! | `{reduce}` | the number of resolution levels to discard |
//! | `{out}` | a comma-separated list of binary PGM files, one per component, for the tool to write |
//! | `{threads}` | the number of threads to decode over: 1, but for a [`Timer`] asked for more |
//!
//! ```text
//! PNJ2K_REF_DECODE="C:\tools\decode.exe -quiet -i {in} -o {out} -reduce {reduce}"
//! ```
//!
//! [`Timer`] runs a tool that times itself and prints the seconds after a
//! fixed text, from a template with `{in}` and `{reduce}` and that text, so
//! that neither starting the process nor writing files is counted. A
//! template with `{threads}` can be timed over several threads.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::{Decoder, Error, JP2_SIGNATURE, Pixels, facts, pgm};

/// A decoder run as a command-line tool, from a template.
#[derive(Debug)]
pub struct Command {
    name: String,
    template: Vec<String>,
    dir: PathBuf,
}

impl Command {
    /// The decoder whose template the environment variable `var` holds, or
    /// `None` where it is unset.
    ///
    /// # Errors
    ///
    /// The template is empty or has no `{in}` or `{out}`.
    #[must_use]
    pub fn from_env(var: &str) -> Option<Result<Self, Error>> {
        let template = env::var(var).ok()?;
        Some(Self::new(var, &template))
    }

    /// A decoder named `name` that runs `template`.
    ///
    /// # Errors
    ///
    /// The template is empty or has no `{in}` or `{out}`.
    pub fn new(name: &str, template: &str) -> Result<Self, Error> {
        /// Counts instances, so that each has a directory of its own and
        /// instances on several threads do not share files.
        static INSTANCES: AtomicU32 = AtomicU32::new(0);
        let template = split(template)?;
        let has = |p: &str| template.iter().any(|a| a.contains(p));
        if template.is_empty() || !has("{in}") || !has("{out}") {
            return Err(Error::new(format!(
                "{name}: a template needs {{in}} and {{out}}"
            )));
        }
        let n = INSTANCES.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("pnj2k-oracle-{}-{n}", process::id()));
        Ok(Self {
            name: name.to_owned(),
            template,
            dir,
        })
    }

    fn arguments(&self, input: &str, outputs: &str, reduce: u8, threads: usize) -> Vec<String> {
        self.template
            .iter()
            .map(|a| {
                a.replace("{in}", input)
                    .replace("{out}", outputs)
                    .replace("{reduce}", &reduce.to_string())
                    .replace("{threads}", &threads.to_string())
            })
            .collect()
    }
}

impl Decoder for Command {
    fn name(&self) -> &str {
        &self.name
    }

    fn decode(&mut self, data: &[u8], reduce: u8) -> Result<Pixels, Error> {
        let facts = facts::read(data).ok_or_else(|| Error::new("no codestream headers"))?;
        let channels = u32::from(facts.components);
        fs::create_dir_all(&self.dir).map_err(|e| Error::new(e.to_string()))?;
        let input = self.dir.join(if data.starts_with(JP2_SIGNATURE) {
            "in.jp2"
        } else {
            "in.j2c"
        });
        fs::write(&input, data).map_err(|e| Error::new(e.to_string()))?;
        let outputs: Vec<PathBuf> = (0..channels)
            .map(|c| self.dir.join(format!("out{c}.pgm")))
            .collect();
        for o in &outputs {
            let _ = fs::remove_file(o);
        }
        let list = outputs
            .iter()
            .map(|o| o.display().to_string())
            .collect::<Vec<_>>()
            .join(",");
        let args = self.arguments(&input.display().to_string(), &list, reduce, 1);
        let output = process::Command::new(&args[0])
            .args(&args[1..])
            .output()
            .map_err(|e| Error::new(format!("{}: {e}", args[0])))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::new(format!("{}: {}", output.status, stderr.trim())));
        }
        let mut planes = Vec::with_capacity(outputs.len());
        for o in &outputs {
            let file = fs::read(o).map_err(|e| Error::new(format!("{}: {e}", o.display())))?;
            planes.push(pgm::read(&file).map_err(Error::new)?);
        }
        interleave(&planes)
    }
}

impl Drop for Command {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A command-line tool that times its own decode and reports the seconds
/// after a fixed text in its output.
#[derive(Debug)]
pub struct Timer {
    command: Command,
    pattern: String,
}

impl Timer {
    /// The timer whose template the environment variable `var` holds and
    /// whose report the variable `pattern_var` names, or `None` where either
    /// is unset.
    ///
    /// # Errors
    ///
    /// The template is empty or has no `{in}`.
    #[must_use]
    pub fn from_env(var: &str, pattern_var: &str) -> Option<Result<Self, Error>> {
        let template = env::var(var).ok()?;
        let pattern = env::var(pattern_var).ok()?;
        Some(Self::new(var, &template, &pattern))
    }

    /// A timer named `name` that runs `template` and reads the seconds after
    /// `pattern`.
    ///
    /// # Errors
    ///
    /// The template is empty or has no `{in}`.
    pub fn new(name: &str, template: &str, pattern: &str) -> Result<Self, Error> {
        let args = split(template)?;
        if !args.iter().any(|a| a.contains("{in}")) {
            return Err(Error::new(format!("{name}: a template needs {{in}}")));
        }
        let dir = env::temp_dir().join(format!("pnj2k-oracle-timer-{}", process::id()));
        let command = Command {
            name: name.to_owned(),
            template: args,
            dir,
        };
        Ok(Self {
            command,
            pattern: pattern.to_owned(),
        })
    }

    /// The tool's name, for reports.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.command.name
    }

    /// Writes `data` where the tool reads it, once for any number of runs.
    ///
    /// # Errors
    ///
    /// The file cannot be written.
    pub fn prepare(&self, data: &[u8]) -> Result<PathBuf, Error> {
        fs::create_dir_all(&self.command.dir).map_err(|e| Error::new(e.to_string()))?;
        let name = if data.starts_with(JP2_SIGNATURE) {
            "in.jp2"
        } else {
            "in.j2c"
        };
        let input = self.command.dir.join(name);
        fs::write(&input, data).map_err(|e| Error::new(e.to_string()))?;
        Ok(input)
    }

    /// Whether the template passes the tool a thread count: whether it has
    /// `{threads}`.
    #[must_use]
    pub fn threaded(&self) -> bool {
        self.command
            .template
            .iter()
            .any(|a| a.contains("{threads}"))
    }

    /// Runs the tool on a prepared input, asking it for `threads` threads,
    /// and gives the seconds it reports.
    ///
    /// # Errors
    ///
    /// The tool fails or reports no time.
    pub fn time(&self, input: &std::path::Path, reduce: u8, threads: usize) -> Result<f64, Error> {
        let args = self
            .command
            .arguments(&input.display().to_string(), "", reduce, threads);
        let output = process::Command::new(&args[0])
            .args(&args[1..])
            .output()
            .map_err(|e| Error::new(format!("{}: {e}", args[0])))?;
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            return Err(Error::new(format!("{}: {}", output.status, text.trim())));
        }
        seconds_after(&text, &self.pattern)
            .ok_or_else(|| Error::new(format!("{}: no time after {:?}", self.name(), self.pattern)))
    }
}

/// The number that follows the first `pattern` in `text`.
fn seconds_after(text: &str, pattern: &str) -> Option<f64> {
    let rest = &text[text.find(pattern)? + pattern.len()..];
    let rest = rest.trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn interleave(planes: &[(u32, u32, Vec<u8>)]) -> Result<Pixels, Error> {
    let (width, height) = planes.first().map(|p| (p.0, p.1)).unwrap_or_default();
    if planes.iter().any(|p| (p.0, p.1) != (width, height)) {
        return Err(Error::new("components differ in size"));
    }
    let channels = planes.len();
    let mut data = vec![0; width as usize * height as usize * channels];
    for (c, plane) in planes.iter().enumerate() {
        for (i, &v) in plane.2.iter().enumerate() {
            data[i * channels + c] = v;
        }
    }
    Ok(Pixels {
        width,
        height,
        channels: channels as u32,
        data,
    })
}

/// Splits a command line on whitespace, keeping what double quotes enclose
/// together and dropping the quotes.
fn split(line: &str) -> Result<Vec<String>, Error> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return Err(Error::new("unbalanced quotes in a command template"));
    }
    if started {
        args.push(current);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_whitespace_and_keeps_quoted_spaces() {
        let args = split(r#""C:\Program Files\x.exe"  -i {in} -o "" -r {reduce}"#).unwrap();
        assert_eq!(
            args,
            [
                r"C:\Program Files\x.exe",
                "-i",
                "{in}",
                "-o",
                "",
                "-r",
                "{reduce}"
            ]
        );
        split(r#"a "b"#).unwrap_err();
    }

    #[test]
    fn fills_the_placeholders() {
        let c = Command::new("t", "dec -i {in} -o {out} -reduce {reduce}").unwrap();
        assert_eq!(
            c.arguments("a.j2c", "c0.pgm,c1.pgm", 2, 1),
            ["dec", "-i", "a.j2c", "-o", "c0.pgm,c1.pgm", "-reduce", "2"]
        );
    }

    #[test]
    fn a_timer_passes_the_threads_its_template_names() {
        let t = Timer::new("t", "dec -i {in} -threads {threads} -r {reduce}", "x").unwrap();
        assert!(t.threaded());
        assert_eq!(
            t.command.arguments("a.j2c", "", 1, 12),
            ["dec", "-i", "a.j2c", "-threads", "12", "-r", "1"]
        );
        assert!(!Timer::new("t", "dec -i {in}", "x").unwrap().threaded());
    }

    #[test]
    fn needs_input_and_output() {
        Command::new("t", "dec -i {in}").unwrap_err();
        Command::new("t", "").unwrap_err();
    }

    #[test]
    fn reads_the_seconds_after_the_pattern() {
        let text = "Header\nDecode time = 0.259000 seconds (0.02 us/sample)\n";
        assert_eq!(seconds_after(text, "Decode time ="), Some(0.259));
        assert_eq!(seconds_after(text, "Missing"), None);
        Timer::new("t", "dec -o {out}", "x").unwrap_err();
    }

    #[test]
    fn interleaves_planes() {
        let p = interleave(&[(2, 1, vec![1, 2]), (2, 1, vec![3, 4])]).unwrap();
        assert_eq!((p.width, p.height, p.channels), (2, 1, 2));
        assert_eq!(p.data, [1, 3, 2, 4]);
        interleave(&[(2, 1, vec![1, 2]), (1, 1, vec![3])]).unwrap_err();
    }
}

/// An encoder run as a command-line tool, from a template held in an
/// environment variable, as [`Command`] runs a decoder. Four placeholders
/// are replaced in each argument:
///
/// | Placeholder | Replaced by |
/// |---|---|
/// | `{in}` | a comma-separated list of binary PGM files, one per component, for the tool to read |
/// | `{out}` | the codestream file for the tool to write |
/// | `{rates}` | each quality layer's size, cumulative, as bits per pixel, comma-separated |
/// | `{layers}` | the number of quality layers |
///
/// ```text
/// PNJ2K_REF_ENCODE="C:\tools\encode.exe -i {in} -o {out} -rate {rates} Clayers={layers}"
/// ```
#[derive(Debug)]
pub struct EncodeCommand {
    name: String,
    template: Vec<String>,
    dir: PathBuf,
}

impl EncodeCommand {
    /// The encoder whose template the environment variable `var` holds, or
    /// `None` where it is unset.
    ///
    /// # Errors
    ///
    /// The template is empty or has no `{in}` or `{out}`.
    #[must_use]
    pub fn from_env(var: &str) -> Option<Result<Self, Error>> {
        let template = env::var(var).ok()?;
        Some(Self::new(var, &template))
    }

    /// An encoder named `name` that runs `template`.
    ///
    /// # Errors
    ///
    /// The template is empty or has no `{in}` or `{out}`.
    pub fn new(name: &str, template: &str) -> Result<Self, Error> {
        /// Counts instances, so that each has a directory of its own and
        /// instances on several threads do not share files.
        static INSTANCES: AtomicU32 = AtomicU32::new(0);
        let template = split(template)?;
        let has = |p: &str| template.iter().any(|a| a.contains(p));
        if template.is_empty() || !has("{in}") || !has("{out}") {
            return Err(Error::new(format!(
                "{name}: a template needs {{in}} and {{out}}"
            )));
        }
        let n = INSTANCES.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("pnj2k-oracle-enc-{}-{n}", process::id()));
        Ok(Self {
            name: name.to_owned(),
            template,
            dir,
        })
    }

    /// The tool's name, its variable's.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Encodes `comps` interleaved 8-bit channels of a `width` by `height`
    /// image, rows top to bottom, with quality layers ending at
    /// `layer_bytes`.
    ///
    /// # Errors
    ///
    /// The files cannot be written or read, or the tool fails.
    pub fn encode(
        &mut self,
        px: &[u8],
        width: u32,
        height: u32,
        comps: u8,
        layer_bytes: &[u32],
    ) -> Result<Vec<u8>, Error> {
        fs::create_dir_all(&self.dir).map_err(|e| Error::new(e.to_string()))?;
        let n = usize::from(comps);
        let mut inputs = Vec::with_capacity(n);
        for c in 0..n {
            let path = self.dir.join(format!("in{c}.pgm"));
            let mut file = format!("P5\n{width} {height}\n255\n").into_bytes();
            file.extend(px.iter().skip(c).step_by(n));
            fs::write(&path, file).map_err(|e| Error::new(e.to_string()))?;
            inputs.push(path.display().to_string());
        }
        let out = self.dir.join("out.j2c");
        let _ = fs::remove_file(&out);
        let pixels = f64::from(width) * f64::from(height);
        let rates = layer_bytes
            .iter()
            .map(|&b| format!("{:.6}", f64::from(b) * 8.0 / pixels))
            .collect::<Vec<_>>()
            .join(",");
        let args: Vec<String> = self
            .template
            .iter()
            .map(|a| {
                a.replace("{in}", &inputs.join(","))
                    .replace("{out}", &out.display().to_string())
                    .replace("{rates}", &rates)
                    .replace("{layers}", &layer_bytes.len().to_string())
            })
            .collect();
        let output = process::Command::new(&args[0])
            .args(&args[1..])
            .output()
            .map_err(|e| Error::new(format!("{}: {e}", args[0])))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(Error::new(format!("{}: {}", output.status, stderr.trim())));
        }
        fs::read(&out).map_err(|e| Error::new(format!("{}: {e}", out.display())))
    }
}

impl Drop for EncodeCommand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

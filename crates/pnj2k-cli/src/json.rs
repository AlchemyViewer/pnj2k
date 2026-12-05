//! A JSON value and its writer: enough for `info --json`, with keys in the
//! order they are given and two spaces of indentation per level.

use std::fmt::Write;

/// A JSON value.
#[derive(Debug)]
pub(crate) enum Value {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A non-negative integer.
    Number(u64),
    /// A real number, finite; written as `null` otherwise.
    Real(f64),
    /// A string.
    String(String),
    /// An array.
    Array(Vec<Value>),
    /// An object, its keys in the order written.
    Object(Vec<(&'static str, Value)>),
}

impl Value {
    /// The value as JSON text, indented, with a final newline.
    pub(crate) fn to_pretty(&self) -> String {
        let mut out = String::new();
        self.write(&mut out, 0);
        out.push('\n');
        out
    }

    fn is_scalar(&self) -> bool {
        !matches!(self, Value::Array(_) | Value::Object(_))
    }

    fn write(&self, out: &mut String, indent: usize) {
        match self {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => {
                let _ = write!(out, "{n}");
            }
            Value::Real(n) if !n.is_finite() => out.push_str("null"),
            // Rust writes the shortest digits that read back as the value,
            // with no exponent; past these, an exponent keeps it short.
            Value::Real(n) if *n != 0.0 && !(1e-6..1e15).contains(&n.abs()) => {
                let _ = write!(out, "{n:e}");
            }
            Value::Real(n) => {
                let _ = write!(out, "{n}");
            }
            Value::String(s) => write_string(out, s),
            Value::Array(items) if items.is_empty() => out.push_str("[]"),
            // An array of scalars stays on one line.
            Value::Array(items) if items.iter().all(Value::is_scalar) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    item.write(out, indent);
                }
                out.push(']');
            }
            Value::Array(items) => {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    pad(out, indent + 2);
                    item.write(out, indent + 2);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                pad(out, indent);
                out.push(']');
            }
            Value::Object(fields) if fields.is_empty() => out.push_str("{}"),
            Value::Object(fields) => {
                out.push_str("{\n");
                for (i, (key, value)) in fields.iter().enumerate() {
                    pad(out, indent + 2);
                    write_string(out, key);
                    out.push_str(": ");
                    value.write(out, indent + 2);
                    out.push_str(if i + 1 < fields.len() { ",\n" } else { "\n" });
                }
                pad(out, indent);
                out.push('}');
            }
        }
    }
}

fn pad(out: &mut String, n: usize) {
    out.extend(std::iter::repeat_n(' ', n));
}

/// Writes `s` as a JSON string, escaping what JSON requires, and DEL and
/// the C1 controls too, which JSON allows raw but a terminal shown the
/// output would act on: a comment's text is the file's.
fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 || ('\u{7F}'..='\u{9F}').contains(&c) => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl From<u8> for Value {
    fn from(n: u8) -> Self {
        Value::Number(n.into())
    }
}

impl From<u16> for Value {
    fn from(n: u16) -> Self {
        Value::Number(n.into())
    }
}

impl From<u32> for Value {
    fn from(n: u32) -> Self {
        Value::Number(n.into())
    }
}

impl From<u64> for Value {
    fn from(n: u64) -> Self {
        Value::Number(n)
    }
}

impl From<usize> for Value {
    fn from(n: usize) -> Self {
        Value::Number(n as u64)
    }
}

impl From<f64> for Value {
    fn from(n: f64) -> Self {
        Value::Real(n)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_owned())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s)
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Null, Into::into)
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Self {
        Value::Array(v.into_iter().map(Into::into).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::Value;

    #[test]
    fn strings_are_escaped() {
        let v = Value::from("a\"b\\c\nd\u{1}");
        assert_eq!(v.to_pretty(), "\"a\\\"b\\\\c\\nd\\u0001\"\n");
    }

    /// DEL and the C1 controls, which a comment may hold and a terminal
    /// acts on, are escaped; the characters about them are not.
    #[test]
    fn del_and_c1_controls_are_escaped() {
        let v = Value::from("~\u{7F}\u{80}\u{9B}\u{9F}\u{A0}é");
        assert_eq!(v.to_pretty(), "\"~\\u007f\\u0080\\u009b\\u009f\u{A0}é\"\n");
    }

    #[test]
    fn objects_and_arrays_are_indented() {
        let v = Value::Object(vec![
            ("a", Value::from(vec![1u32, 2])),
            (
                "b",
                Value::Array(vec![Value::Object(vec![("c", Value::Null)])]),
            ),
            ("d", Value::Array(Vec::new())),
        ]);
        let want = "{\n  \"a\": [1, 2],\n  \"b\": [\n    {\n      \"c\": null\n    }\n  ],\n  \"d\": []\n}\n";
        assert_eq!(v.to_pretty(), want);
    }

    #[test]
    fn reals_are_written_short() {
        let v = Value::from(vec![3780.0, 0.055, 1e128, -2.5e-9, 0.0, f64::INFINITY]);
        assert_eq!(v.to_pretty(), "[3780, 0.055, 1e128, -2.5e-9, 0, null]\n");
    }
}

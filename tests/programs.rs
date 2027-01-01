//! Whole programs with the output CPython 3.15 gives for them.
//!
//! Each `tests/data/programs/<topic>.txt` holds sections of the form
//!
//! ```text
//! #== name
//! <program>
//! #-- expected
//! <stdout, `--err--`, stderr, `rc=<exit status>`>
//! ```
//!
//! A section's program is written to a file and run through the built `python`
//! binary; the directory it ran from reads `DIR` and heap addresses `0xADDR`.
//! The expected text is CPython's own, never this port's.

use std::path::Path;
use std::process::Command;

/// `text` with every `0x…` address of six digits or more as `0xADDR`.
fn mask_addresses(text: &str) -> String {
    let mut parts = text.split("0x");
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let digits = part
            .bytes()
            .take_while(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            .count();
        out.push_str("0x");
        if digits >= 6 {
            out.push_str("ADDR");
            out.push_str(&part[digits..]);
        } else {
            out.push_str(part);
        }
    }
    out
}

/// Run `program` as `<dir>/<name>.py` and render it as an expected block.
fn run(dir: &Path, name: &str, program: &str) -> String {
    let file = dir.join(format!("{name}.py"));
    std::fs::write(&file, program).expect("write program");
    let out = Command::new(env!("CARGO_BIN_EXE_python"))
        .arg(&file)
        .current_dir(dir)
        .envs([
            ("PYTHONHASHSEED", "0"),
            ("NO_COLOR", "1"),
            ("PYTHONRS_CACHE", "0"),
        ])
        .output()
        .expect("spawn python");
    let text = format!(
        "{}--err--\n{}rc={}\n",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        out.status.code().unwrap_or(-1)
    );
    mask_addresses(&text.replace(&*dir.to_string_lossy(), "DIR"))
}

/// Run every section of `topic` and report all that differ.
fn check(topic: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data/programs")
        .join(format!("{topic}.txt"));
    let corpus = std::fs::read_to_string(&path).expect("read corpus");
    let tmp = tempfile::tempdir().expect("temp dir");
    let dir = tmp.path().canonicalize().expect("canonical temp dir");
    let mut failures = String::new();
    let sections: Vec<&str> = corpus.split("#== ").skip(1).collect();
    assert!(!sections.is_empty(), "{topic}.txt has no sections");
    for section in sections {
        let (name, rest) = section.split_once('\n').expect("section name");
        let (program, expected) = rest
            .split_once("#-- expected\n")
            .unwrap_or_else(|| panic!("{topic}/{name} has no expected block"));
        let got = run(&dir, name, program);
        if got != expected {
            failures.push_str(&format!(
                "== {topic}/{name}\n-- expected\n{expected}-- got\n{got}"
            ));
        }
    }
    assert!(failures.is_empty(), "{failures}");
}

/// The type parameters are CPython's own objects, as the bridge makes them.
#[cfg(feature = "stdlib-ffi")]
#[test]
fn type_parameters() {
    check("type_params");
}

#[test]
fn syntax_error_reports() {
    check("syntax");
}

#[cfg(feature = "stdlib-ffi")]
#[test]
fn class_creation() {
    check("classes");
}

#[test]
fn exception_objects() {
    check("exceptions");
}

#[test]
fn generator_delegation() {
    check("generators");
}

/// `IntEnum`, `StrEnum`, `NamedTuple`, `Decimal` and the mappings CPython makes,
/// used where native code reads a number, a string, a tuple or a mapping.
#[cfg(feature = "stdlib-ffi")]
#[test]
fn bridged_values_in_native_operations() {
    check("bridged_values");
}

/// Iteration order after removals, pops and in-place operators.
#[cfg(feature = "stdlib-ffi")]
#[test]
fn set_iteration_order() {
    check("sets");
}

#[test]
fn regular_expressions() {
    check("regex");
}

#[test]
fn ranges_past_machine_integers() {
    check("ranges");
}

/// The lines and carets of a traceback, operation by operation.
#[test]
fn traceback_positions() {
    check("positions");
}

#[test]
fn invalid_bindings() {
    check("bindings");
}

#[cfg(feature = "stdlib-ffi")]
#[test]
fn math_and_time_functions() {
    check("math_time");
}

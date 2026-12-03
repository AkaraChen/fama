//! Go-based formatters via FFI: Go (`go/format`), Shell (`mvdan/sh`),
//! HCL/Terraform (`hclwrite`), Starlark/Bazel (`buildifier`), CUE (`cue/format`),
//! Jsonnet (`go-jsonnet`), and Rego (`opa/v1/format`).

use fama_common::{FormatConfig, Formatter, IndentStyle};
use libc::{c_char, c_uint, size_t};
use std::ffi::CStr;
use std::path::Path;
use std::slice;

extern "C" {
	fn FormatShell(
		source: *const c_char,
		source_len: size_t,
		indent: c_uint,
		err_out: *mut *mut c_char,
	) -> *mut c_char;
	fn FormatShellBatch(
		sources: *const *const c_char,
		lengths: *const size_t,
		count: size_t,
		indent: c_uint,
		errs_out: *mut *mut *mut c_char,
	) -> *mut *mut c_char;
	fn FormatGo(
		source: *const c_char,
		source_len: size_t,
		err_out: *mut *mut c_char,
	) -> *mut c_char;
	fn FormatGoBatch(
		sources: *const *const c_char,
		lengths: *const size_t,
		count: size_t,
		errs_out: *mut *mut *mut c_char,
	) -> *mut *mut c_char;
	fn FormatHcl(
		source: *const c_char,
		source_len: size_t,
		err_out: *mut *mut c_char,
	) -> *mut c_char;
	fn FormatHclBatch(
		sources: *const *const c_char,
		lengths: *const size_t,
		count: size_t,
		errs_out: *mut *mut *mut c_char,
	) -> *mut *mut c_char;
	fn FormatStarlark(
		source: *const c_char,
		source_len: size_t,
		filename: *const c_char,
		filename_len: size_t,
		err_out: *mut *mut c_char,
	) -> *mut c_char;
	fn FormatCue(
		source: *const c_char,
		source_len: size_t,
		use_tabs: c_uint,
		indent_width: c_uint,
		err_out: *mut *mut c_char,
	) -> *mut c_char;
	fn FormatJsonnet(
		source: *const c_char,
		source_len: size_t,
		filename: *const c_char,
		filename_len: size_t,
		indent_width: c_uint,
		err_out: *mut *mut c_char,
	) -> *mut c_char;
	fn FormatRego(
		source: *const c_char,
		source_len: size_t,
		filename: *const c_char,
		filename_len: size_t,
		err_out: *mut *mut c_char,
	) -> *mut c_char;
	fn FreeString(str: *mut c_char);
	fn FreeStringArray(arr: *mut *mut c_char, count: size_t);
}

fn get_indent() -> c_uint {
	let config = FormatConfig::default();
	match config.indent_style {
		IndentStyle::Tabs => 0,
		IndentStyle::Spaces => config.indent_width as c_uint,
	}
}

/// Convert a `(c_result, err_ptr)` pair returned by a Go FFI function into
/// `Result<String, String>` and free whichever C string was allocated.
unsafe fn take_c_result(
	c_result: *mut c_char,
	c_err: *mut c_char,
) -> Result<String, String> {
	if !c_err.is_null() {
		let msg = unsafe { CStr::from_ptr(c_err) }
			.to_str()
			.unwrap_or("Invalid UTF-8 in formatter error")
			.to_string();
		unsafe { FreeString(c_err) };
		if !c_result.is_null() {
			unsafe { FreeString(c_result) };
		}
		return Err(msg);
	}
	if c_result.is_null() {
		return Err("Formatter returned null".to_string());
	}
	let result = unsafe { CStr::from_ptr(c_result) }
		.to_str()
		.map(|s| s.to_string())
		.map_err(|e| format!("Invalid UTF-8: {}", e));
	unsafe { FreeString(c_result) };
	result
}

/// Convert a `(c_results, c_errs)` pair returned by a Go batch FFI function
/// into `Vec<Result<String, String>>` and free both C arrays (including any
/// non-null entries).
///
/// Per-slot protocol:
/// - `c_errs != null && c_errs[i] != null` => `Err(msg)` (isolated slot error)
/// - `c_results[i] == null` => `Ok(sources[i].to_owned())` (unchanged fast-path)
/// - `c_results[i] != null` => `Ok(formatted)` (changed output)
unsafe fn take_c_batch_results(
	sources: &[&str],
	c_results: *mut *mut c_char,
	c_errs: *mut *mut c_char,
) -> Vec<Result<String, String>> {
	let count = sources.len();
	if c_results.is_null() {
		if !c_errs.is_null() {
			unsafe { FreeStringArray(c_errs, count as size_t) };
		}
		return sources
			.iter()
			.map(|_| Err("Formatter returned null".to_string()))
			.collect();
	}

	let results_slice = unsafe { slice::from_raw_parts(c_results, count) };
	let errs_slice = if c_errs.is_null() {
		None
	} else {
		Some(unsafe { slice::from_raw_parts(c_errs, count) })
	};

	let mut results = Vec::with_capacity(count);
	for (i, (&src, &c_res)) in sources.iter().zip(results_slice).enumerate() {
		if let Some(errs) = errs_slice {
			let c_err = errs[i];
			if !c_err.is_null() {
				let msg = unsafe { CStr::from_ptr(c_err) }
					.to_str()
					.unwrap_or("Invalid UTF-8 in formatter error")
					.to_string();
				results.push(Err(msg));
				continue;
			}
		}

		if c_res.is_null() {
			results.push(Ok(src.to_owned()));
		} else {
			let formatted = unsafe { CStr::from_ptr(c_res) }
				.to_str()
				.map(str::to_owned)
				.map_err(|e| format!("Invalid UTF-8: {e}"));
			results.push(formatted);
		}
	}

	unsafe { FreeStringArray(c_results, count as size_t) };
	if !c_errs.is_null() {
		unsafe { FreeStringArray(c_errs, count as size_t) };
	}

	results
}

pub fn format_shell(source: &str, _file_path: &str) -> Result<String, String> {
	let mut c_err: *mut c_char = std::ptr::null_mut();
	let c_result = unsafe {
		FormatShell(
			source.as_ptr() as *const c_char,
			source.len() as size_t,
			get_indent(),
			&mut c_err,
		)
	};
	unsafe { take_c_result(c_result, c_err) }
}

pub fn format_shell_batch(sources: &[&str]) -> Vec<Result<String, String>> {
	if sources.is_empty() {
		return Vec::new();
	}

	let c_ptrs: Vec<*const c_char> =
		sources.iter().map(|s| s.as_ptr() as *const c_char).collect();
	let lengths: Vec<size_t> =
		sources.iter().map(|s| s.len() as size_t).collect();
	let mut c_errs: *mut *mut c_char = std::ptr::null_mut();

	let c_results = unsafe {
		FormatShellBatch(
			c_ptrs.as_ptr(),
			lengths.as_ptr(),
			sources.len() as size_t,
			get_indent(),
			&mut c_errs,
		)
	};
	unsafe { take_c_batch_results(sources, c_results, c_errs) }
}

pub fn format_go(source: &str, _file_path: &str) -> Result<String, String> {
	let mut c_err: *mut c_char = std::ptr::null_mut();
	let c_result = unsafe {
		FormatGo(
			source.as_ptr() as *const c_char,
			source.len() as size_t,
			&mut c_err,
		)
	};
	unsafe { take_c_result(c_result, c_err) }
}

pub fn format_go_batch(sources: &[&str]) -> Vec<Result<String, String>> {
	if sources.is_empty() {
		return Vec::new();
	}

	let c_ptrs: Vec<*const c_char> =
		sources.iter().map(|s| s.as_ptr() as *const c_char).collect();
	let lengths: Vec<size_t> =
		sources.iter().map(|s| s.len() as size_t).collect();
	let mut c_errs: *mut *mut c_char = std::ptr::null_mut();

	let c_results = unsafe {
		FormatGoBatch(
			c_ptrs.as_ptr(),
			lengths.as_ptr(),
			sources.len() as size_t,
			&mut c_errs,
		)
	};
	unsafe { take_c_batch_results(sources, c_results, c_errs) }
}

pub fn format_hcl(source: &str, _file_path: &str) -> Result<String, String> {
	let mut c_err: *mut c_char = std::ptr::null_mut();
	let c_result = unsafe {
		FormatHcl(
			source.as_ptr() as *const c_char,
			source.len() as size_t,
			&mut c_err,
		)
	};
	unsafe { take_c_result(c_result, c_err) }
}

pub fn format_hcl_batch(sources: &[&str]) -> Vec<Result<String, String>> {
	if sources.is_empty() {
		return Vec::new();
	}

	let c_ptrs: Vec<*const c_char> =
		sources.iter().map(|s| s.as_ptr() as *const c_char).collect();
	let lengths: Vec<size_t> =
		sources.iter().map(|s| s.len() as size_t).collect();
	let mut c_errs: *mut *mut c_char = std::ptr::null_mut();

	let c_results = unsafe {
		FormatHclBatch(
			c_ptrs.as_ptr(),
			lengths.as_ptr(),
			sources.len() as size_t,
			&mut c_errs,
		)
	};
	unsafe { take_c_batch_results(sources, c_results, c_errs) }
}

pub fn format_starlark(
	source: &str,
	file_path: &str,
) -> Result<String, String> {
	let name = if file_path.is_empty() {
		"BUILD.bazel"
	} else {
		file_path
	};
	let mut c_err: *mut c_char = std::ptr::null_mut();
	let c_result = unsafe {
		FormatStarlark(
			source.as_ptr() as *const c_char,
			source.len() as size_t,
			name.as_ptr() as *const c_char,
			name.len() as size_t,
			&mut c_err,
		)
	};
	unsafe { take_c_result(c_result, c_err) }
}

pub fn format_cue(source: &str, _file_path: &str) -> Result<String, String> {
	let config = FormatConfig::default();
	let use_tabs = match config.indent_style {
		IndentStyle::Tabs => 1,
		IndentStyle::Spaces => 0,
	};
	let mut c_err: *mut c_char = std::ptr::null_mut();
	let c_result = unsafe {
		FormatCue(
			source.as_ptr() as *const c_char,
			source.len() as size_t,
			use_tabs,
			config.indent_width as c_uint,
			&mut c_err,
		)
	};
	unsafe { take_c_result(c_result, c_err) }
}

pub fn format_jsonnet(
	source: &str,
	file_path: &str,
) -> Result<String, String> {
	let config = FormatConfig::default();
	let name = if file_path.is_empty() {
		"input.jsonnet"
	} else {
		file_path
	};
	let mut c_err: *mut c_char = std::ptr::null_mut();
	let c_result = unsafe {
		FormatJsonnet(
			source.as_ptr() as *const c_char,
			source.len() as size_t,
			name.as_ptr() as *const c_char,
			name.len() as size_t,
			config.indent_width as c_uint,
			&mut c_err,
		)
	};
	unsafe { take_c_result(c_result, c_err) }
}

pub fn format_rego(source: &str, file_path: &str) -> Result<String, String> {
	let name = if file_path.is_empty() {
		"policy.rego"
	} else {
		file_path
	};
	let mut c_err: *mut c_char = std::ptr::null_mut();
	let c_result = unsafe {
		FormatRego(
			source.as_ptr() as *const c_char,
			source.len() as size_t,
			name.as_ptr() as *const c_char,
			name.len() as size_t,
			&mut c_err,
		)
	};
	unsafe { take_c_result(c_result, c_err) }
}

const STARLARK_FILENAMES: &[&str] = &[
	"BUILD",
	"BUILD.bazel",
	"WORKSPACE",
	"WORKSPACE.bazel",
	"MODULE.bazel",
];

/// Go formatter (`go/format`) with batch FFI support.
pub struct GoFormatter;

impl Formatter for GoFormatter {
	fn name(&self) -> &'static str {
		"go"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["go"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_go(content, path.to_str().unwrap_or(""))
	}

	fn supports_batch(&self) -> bool {
		true
	}

	fn batch_is_parallel(&self) -> bool {
		true
	}

	fn format_batch(&self, contents: &[&str]) -> Vec<Result<String, String>> {
		format_go_batch(contents)
	}
}

/// Shell formatter (`mvdan/sh`) with batch FFI support.
pub struct ShellFormatter;

impl Formatter for ShellFormatter {
	fn name(&self) -> &'static str {
		"shell"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["sh", "bash", "zsh"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_shell(content, path.to_str().unwrap_or(""))
	}

	fn supports_batch(&self) -> bool {
		true
	}

	fn batch_is_parallel(&self) -> bool {
		true
	}

	fn format_batch(&self, contents: &[&str]) -> Vec<Result<String, String>> {
		format_shell_batch(contents)
	}
}

/// HCL / Terraform formatter (`hclwrite`) with batch FFI support.
pub struct HclFormatter;

impl Formatter for HclFormatter {
	fn name(&self) -> &'static str {
		"hcl"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["hcl", "tf", "tfvars"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_hcl(content, path.to_str().unwrap_or(""))
	}

	fn supports_batch(&self) -> bool {
		true
	}

	fn batch_is_parallel(&self) -> bool {
		true
	}

	fn format_batch(&self, contents: &[&str]) -> Vec<Result<String, String>> {
		format_hcl_batch(contents)
	}
}

/// Starlark / Bazel formatter (`buildifier`).
pub struct StarlarkFormatter;

impl Formatter for StarlarkFormatter {
	fn name(&self) -> &'static str {
		"starlark"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["bzl", "star"]
	}

	fn matches_filename(&self, name: &str) -> bool {
		STARLARK_FILENAMES.contains(&name)
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_starlark(content, path.to_str().unwrap_or(""))
	}
}

/// CUE formatter (`cue/format`).
pub struct CueFormatter;

impl Formatter for CueFormatter {
	fn name(&self) -> &'static str {
		"cue"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["cue"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_cue(content, path.to_str().unwrap_or(""))
	}
}

/// Jsonnet formatter (`go-jsonnet`).
pub struct JsonnetFormatter;

impl Formatter for JsonnetFormatter {
	fn name(&self) -> &'static str {
		"jsonnet"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["jsonnet", "libsonnet"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_jsonnet(content, path.to_str().unwrap_or(""))
	}
}

/// Rego formatter (`opa/v1/format`).
pub struct RegoFormatter;

impl Formatter for RegoFormatter {
	fn name(&self) -> &'static str {
		"rego"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["rego"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_rego(content, path.to_str().unwrap_or(""))
	}
}

/// All Go-FFI-backed formatters registered by `fama`.
pub const FORMATTERS: &[&dyn Formatter] = &[
	&GoFormatter,
	&ShellFormatter,
	&HclFormatter,
	&StarlarkFormatter,
	&CueFormatter,
	&JsonnetFormatter,
	&RegoFormatter,
];

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_formatters_metadata_and_batch_support() {
		assert_eq!(FORMATTERS.len(), 7);
		let names: Vec<&str> = FORMATTERS.iter().map(|f| f.name()).collect();
		assert_eq!(
			names,
			vec!["go", "shell", "hcl", "starlark", "cue", "jsonnet", "rego"]
		);

		assert!(GoFormatter.supports_batch());
		assert!(GoFormatter.batch_is_parallel());
		assert!(ShellFormatter.supports_batch());
		assert!(ShellFormatter.batch_is_parallel());
		assert!(HclFormatter.supports_batch());
		assert!(HclFormatter.batch_is_parallel());
		assert!(!StarlarkFormatter.supports_batch());
		assert!(!StarlarkFormatter.batch_is_parallel());
		assert!(!CueFormatter.supports_batch());
		assert!(!JsonnetFormatter.supports_batch());
		assert!(!RegoFormatter.supports_batch());
	}

	#[test]
	fn test_format_shell() {
		let source = "#!/bin/bash\necho \"hello\"  ";
		let result = ShellFormatter.format(source, Path::new("test.sh"));
		assert!(result.is_ok());
		assert!(ShellFormatter
			.format("if true; then\n", Path::new("bad.sh"))
			.is_err());
	}

	#[test]
	fn test_format_shell_batch_and_error_isolation() {
		assert!(ShellFormatter.format_batch(&[]).is_empty());

		let already_formatted = "echo \"ok\"\n";
		let sources = vec![
			"echo   \"hello\"  ",
			"if true; then\n", // syntax error (missing fi)
			already_formatted,
			"",
			"for x in a b; do echo $x; done",
			"echo \"unterminated", // syntax error
		];
		let results = ShellFormatter.format_batch(&sources);
		assert_eq!(results.len(), sources.len());

		assert_eq!(results[0].as_deref(), Ok("echo \"hello\"\n"));
		assert!(results[1].is_err(), "expected error for invalid shell");
		assert_eq!(results[2].as_deref(), Ok(already_formatted));
		assert_eq!(results[3].as_deref(), Ok("\n"));
		assert!(
			results[4]
				.as_ref()
				.is_ok_and(|s| s.contains("for x in a b; do")),
			"unexpected slot 4: {:?}",
			results[4]
		);
		assert!(results[5].is_err(), "expected error for unterminated quote");
	}

	#[test]
	fn test_format_go() {
		let source =
			"package main\n\nfunc main() {\nfmt.Println(  \"hello\"  )\n}\n";
		let result = GoFormatter.format(source, Path::new("test.go"));
		assert!(result.is_ok());
		let formatted = result.unwrap();
		// gofmt should normalize spacing
		assert!(formatted.contains("fmt.Println(\"hello\")"));

		assert!(GoFormatter
			.format("package main\nfunc broken( {\n", Path::new("bad.go"))
			.is_err());
	}

	#[test]
	fn test_format_go_already_formatted() {
		let source =
			"package main\n\nfunc main() {\n\tfmt.Println(\"hello\")\n}\n";
		let result = GoFormatter.format(source, Path::new("test.go"));
		assert_eq!(result.as_deref(), Ok(source));
	}

	#[test]
	fn test_format_go_batch_and_error_isolation() {
		assert!(GoFormatter.format_batch(&[]).is_empty());

		let already_formatted =
			"package clean\n\nfunc ok() int {\n\treturn 1\n}\n";
		let sources = vec![
			"package main\nfunc main() { }",
			"package broken\nfunc (((", // syntax error
			already_formatted,
			"package foo\nvar x=1",
			"not valid go at all {{{", // syntax error
		];
		let results = GoFormatter.format_batch(&sources);
		assert_eq!(results.len(), sources.len());

		assert_eq!(results[0].as_deref(), Ok("package main\n\nfunc main() {}\n"));
		assert!(results[1].is_err(), "expected error for invalid go slot 1");
		assert_eq!(results[2].as_deref(), Ok(already_formatted));
		assert_eq!(results[3].as_deref(), Ok("package foo\n\nvar x = 1\n"));
		assert!(results[4].is_err(), "expected error for invalid go slot 4");
	}

	#[test]
	fn test_format_hcl() {
		let source = r#"resource "aws_instance"   "example" {
ami           = "ami-12345"
    instance_type="t2.micro"
}"#;
		let result = HclFormatter.format(source, Path::new("test.hcl"));
		assert!(result.is_ok());
		let formatted = result.unwrap();
		// HCL formatter should normalize spacing
		assert!(formatted.contains("instance_type = "));

		assert!(HclFormatter
			.format("resource \"broken\" { a = ", Path::new("bad.tf"))
			.is_err());
	}

	#[test]
	fn test_format_hcl_batch_and_error_isolation() {
		assert!(HclFormatter.format_batch(&[]).is_empty());

		let already_formatted = "foo = \"bar\"\n";
		let sources = vec![
			r#"foo   =    "bar""#,
			"resource \"broken\" { a = ", // syntax error
			already_formatted,
			r#"baz={x=1}"#,
			"{{{ invalid hcl", // syntax error
		];
		let results = HclFormatter.format_batch(&sources);
		assert_eq!(results.len(), sources.len());

		assert_eq!(results[0].as_deref(), Ok("foo = \"bar\""));
		assert!(results[1].is_err(), "expected error for invalid hcl slot 1");
		assert_eq!(results[2].as_deref(), Ok(already_formatted));
		assert!(
			results[3].as_ref().is_ok_and(|s| s.contains("baz =")),
			"unexpected slot 3: {:?}",
			results[3]
		);
		assert!(results[4].is_err(), "expected error for invalid hcl slot 4");
	}

	#[test]
	fn test_batch_all_unchanged_and_all_errors_memory_safety() {
		// Repeated cycles exercising unchanged-only, error-only, and mixed batches
		// to validate FreeStringArray handling of all-null and partially-null arrays.
		let unchanged = vec![
			"package a\n\nvar x = 1\n",
			"package b\n\nvar y = 2\n",
		];
		let all_err = vec!["package {{{", "func ((("];
		let mixed = vec![
			"package c\nvar z=3",
			"package {{{",
			"package d\n\nvar w = 4\n",
		];

		for _ in 0..32 {
			let r1 = GoFormatter.format_batch(&unchanged);
			assert_eq!(r1.len(), 2);
			assert_eq!(r1[0].as_deref(), Ok(unchanged[0]));
			assert_eq!(r1[1].as_deref(), Ok(unchanged[1]));

			let r2 = GoFormatter.format_batch(&all_err);
			assert_eq!(r2.len(), 2);
			assert!(r2[0].is_err());
			assert!(r2[1].is_err());

			let r3 = GoFormatter.format_batch(&mixed);
			assert_eq!(r3.len(), 3);
			assert_eq!(r3[0].as_deref(), Ok("package c\n\nvar z = 3\n"));
			assert!(r3[1].is_err());
			assert_eq!(r3[2].as_deref(), Ok(mixed[2]));
		}

		// Exercise single-item fast path (n == 1) for both Ok and Err
		let single_ok = GoFormatter.format_batch(&["package s\nvar a=1"]);
		assert_eq!(single_ok, vec![Ok("package s\n\nvar a = 1\n".to_string())]);
		let single_unchanged =
			GoFormatter.format_batch(&["package s\n\nvar a = 1\n"]);
		assert_eq!(
			single_unchanged,
			vec![Ok("package s\n\nvar a = 1\n".to_string())]
		);
		let single_err = GoFormatter.format_batch(&["package {{{"]);
		assert_eq!(single_err.len(), 1);
		assert!(single_err[0].is_err());

		// Exercise multi-worker LPT path (n = 32) across Go, Shell, and HCL
		let large_go: Vec<String> = (0..32)
			.map(|i| match i % 3 {
				0 => format!("package p{i}\nvar x={i}"),
				1 => format!("package p{i}\n\nvar x = {i}\n"),
				_ => format!("package p{i}\nfunc broken({{"),
			})
			.collect();
		let large_go_refs: Vec<&str> =
			large_go.iter().map(String::as_str).collect();
		let large_go_res = GoFormatter.format_batch(&large_go_refs);
		assert_eq!(large_go_res.len(), 32);
		for (i, res) in large_go_res.iter().enumerate() {
			match i % 3 {
				0 | 1 => assert_eq!(
					res.as_deref(),
					Ok(format!("package p{i}\n\nvar x = {i}\n").as_str())
				),
				_ => assert!(res.is_err(), "slot {i} should fail"),
			}
		}
	}

	#[test]
	fn test_format_starlark_and_bazel_filenames() {
		for name in ["BUILD", "BUILD.bazel", "WORKSPACE", "MODULE.bazel"] {
			assert!(StarlarkFormatter.matches_filename(name), "{name}");
		}

		let messy =
			"rust_binary(\nname=\"app\",\nsrcs=[\"main.rs\",\"lib.rs\"],\n)\n";
		let once = StarlarkFormatter
			.format(messy, Path::new("BUILD.bazel"))
			.unwrap();
		assert!(once.contains("name = \"app\""), "{once}");
		let twice = StarlarkFormatter
			.format(&once, Path::new("BUILD.bazel"))
			.unwrap();
		assert_eq!(once, twice);

		let bzl = "def   hello(  x,y=1 ):\n    return  x+y\n";
		let formatted_bzl = StarlarkFormatter
			.format(bzl, Path::new("defs.bzl"))
			.unwrap();
		assert!(
			formatted_bzl.contains("def hello(x, y = 1):"),
			"{formatted_bzl}"
		);

		assert!(StarlarkFormatter
			.format("def broken(:", Path::new("bad.star"))
			.is_err());
	}

	#[test]
	fn test_format_cue() {
		let messy = "package foo\n\na:  {\nb:1,\nc:  \"hi\"\n}\n";
		let once = CueFormatter.format(messy, Path::new("cfg.cue")).unwrap();
		assert!(once.contains("a: {"), "{once}");
		assert!(once.contains("\tb: 1"), "{once}");
		let twice = CueFormatter.format(&once, Path::new("cfg.cue")).unwrap();
		assert_eq!(once, twice);

		assert!(CueFormatter.format("a: {{{", Path::new("bad.cue")).is_err());
	}

	#[test]
	fn test_format_jsonnet() {
		let messy = "local   x=1;  {a:x,b:[1,2,3]}";
		let once = JsonnetFormatter
			.format(messy, Path::new("main.jsonnet"))
			.unwrap();
		assert!(once.contains("local x = 1;"), "{once}");
		let twice = JsonnetFormatter
			.format(&once, Path::new("main.jsonnet"))
			.unwrap();
		assert_eq!(once, twice);

		assert!(JsonnetFormatter
			.format("local x = ;", Path::new("bad.libsonnet"))
			.is_err());
	}

	#[test]
	fn test_format_rego() {
		let v1 = "package example\ndefault allow:=false\nallow if {input.admin==true}\n";
		let once = RegoFormatter.format(v1, Path::new("policy.rego")).unwrap();
		assert!(once.contains("default allow := false"), "{once}");
		let twice = RegoFormatter.format(&once, Path::new("policy.rego")).unwrap();
		assert_eq!(once, twice);

		// Rego v0 fallback
		let v0 = "package legacy\nallow { input.ok == true }\n";
		let formatted_v0 =
			RegoFormatter.format(v0, Path::new("legacy.rego")).unwrap();
		assert!(formatted_v0.contains("allow {"), "{formatted_v0}");

		assert!(RegoFormatter
			.format("package {{{", Path::new("bad.rego"))
			.is_err());
	}
}

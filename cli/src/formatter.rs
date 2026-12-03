// formatter.rs - Format routing logic

use crate::registry::{registry, ResolveOutcome};
use fama_common::Formatter;
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Maximum bytes read when disambiguating shared or content-guarded extensions.
const DISAMBIGUATION_PREFIX_BYTES: usize = 4096;

/// Number of files formatted per batch process invocation. Larger batches
/// amortize process startup further but hold more content in memory.
const BATCH_SIZE: usize = 64;

/// Number of files formatted per internally-parallel batch invocation (e.g.
/// Go FFI worker pool). Large enough to fold typical repositories into a single
/// FFI crossing while still bounding peak memory on very large repositories.
const PARALLEL_BATCH_SIZE: usize = 2048;

/// Statistics collected during formatting
#[derive(Default)]
pub struct FormatStats {
	pub formatted: usize,
	pub unchanged: usize,
	pub errors: Vec<String>,
	pub formatted_files: Vec<PathBuf>,
}

impl FormatStats {
	/// Merge two FormatStats instances (used in parallel reduce)
	pub fn merge(mut self, other: FormatStats) -> FormatStats {
		self.formatted += other.formatted;
		self.unchanged += other.unchanged;
		self.errors.extend(other.errors);
		self.formatted_files.extend(other.formatted_files);
		self
	}
}

/// Record the outcome of formatting one file into the stats
fn record(
	stats: &mut FormatStats,
	file: &Path,
	result: Result<bool, String>,
	debug: bool,
) {
	match result {
		Ok(true) => {
			if debug {
				// Green for formatted files
				eprintln!(
					"{}",
					crate::color::Color::Green
						.paint(&file.display().to_string())
				);
			}
			stats.formatted += 1;
			stats.formatted_files.push(file.to_path_buf());
		}
		Ok(false) => {
			if debug {
				eprintln!("{}", file.display());
			}
			stats.unchanged += 1;
		}
		Err(e) => {
			if debug {
				eprintln!(
					"{}",
					crate::color::Color::Red.paint(&file.display().to_string())
				);
			}
			stats.errors.push(e);
		}
	}
}

/// Read at most `max_bytes` from `path` for extension disambiguation.
fn read_prefix(path: &Path, max_bytes: usize) -> std::io::Result<String> {
	let file = fs::File::open(path)?;
	let mut buf = Vec::with_capacity(max_bytes.min(4096));
	file.take(max_bytes as u64).read_to_end(&mut buf)?;
	Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn route_resolved<'a>(
	id: usize,
	fmt: &'static dyn Formatter,
	file: &'a PathBuf,
	batch_groups: &mut HashMap<usize, (&'static dyn Formatter, Vec<&'a PathBuf>)>,
	other_files: &mut Vec<(&'a PathBuf, Option<&'static dyn Formatter>)>,
) {
	if fmt.supports_batch() {
		batch_groups
			.entry(id)
			.or_insert_with(|| (fmt, Vec::new()))
			.1
			.push(file);
	} else {
		other_files.push((file, Some(fmt)));
	}
}

/// Format all files, parallelizing per file and batching batchable formatters
/// concurrently, with large single files scheduled first (LPT) to minimize
/// tail latency.
pub fn format_files(
	files: &[PathBuf],
	check: bool,
	debug: bool,
) -> FormatStats {
	let reg = registry();
	let mut batch_groups: HashMap<usize, (&'static dyn Formatter, Vec<&PathBuf>)> =
		HashMap::new();
	let mut other_files: Vec<(&PathBuf, Option<&'static dyn Formatter>)> =
		Vec::with_capacity(files.len());
	let mut pre_stats = FormatStats::default();

	for file in files {
		match reg.resolve_path(file) {
			ResolveOutcome::Unique(id, fmt) => {
				route_resolved(
					id,
					fmt,
					file,
					&mut batch_groups,
					&mut other_files,
				);
			}
			ResolveOutcome::NeedsContent => {
				match read_prefix(file, DISAMBIGUATION_PREFIX_BYTES) {
					Ok(prefix) => {
						if let Some((id, fmt)) =
							reg.resolve_with_content(file, &prefix)
						{
							route_resolved(
								id,
								fmt,
								file,
								&mut batch_groups,
								&mut other_files,
							);
						}
						// If no candidate matched (fail-closed), skip gracefully.
					}
					Err(e) => {
						record(
							&mut pre_stats,
							file,
							Err(format!("{}: {}", file.display(), e)),
							debug,
						);
					}
				}
			}
			ResolveOutcome::None => {
				other_files.push((file, None));
			}
		}
	}

	// Single-file fast path: avoid metadata probing and Rayon pool startup.
	if batch_groups.is_empty() && other_files.len() <= 1 {
		for (file, fmt) in other_files {
			let result = format_file_with_formatter(file, fmt, check)
				.map_err(|e| e.to_string());
			record(&mut pre_stats, file, result, debug);
		}
		return pre_stats;
	}

	// Longest-processing-time-first ordering for single-file formatters so large
	// files (e.g. megabyte C/TS bundles) start immediately instead of trailing.
	// Note: we dispatch via a shared AtomicUsize index rather than slice
	// `.par_iter()`, because Rayon splits slices into contiguous chunks of
	// ~N/(2*threads) which would otherwise pack all largest files onto thread 0.
	let sized_others: Vec<(&PathBuf, Option<&'static dyn Formatter>, u64)> =
		if other_files.len() > 1 {
			let mut v: Vec<(&PathBuf, Option<&'static dyn Formatter>, u64)> =
				other_files
					.into_par_iter()
					.map(|(file, fmt)| {
						let len =
							fs::metadata(file).map(|m| m.len()).unwrap_or(0);
						(file, fmt, len)
					})
					.collect();
			v.sort_unstable_by_key(|a| std::cmp::Reverse(a.2));
			v
		} else {
			other_files
				.into_iter()
				.map(|(file, fmt)| (file, fmt, 0))
				.collect()
		};

	let has_batched = !batch_groups.is_empty();
	let run_batched = || {
		let groups: Vec<(&'static dyn Formatter, Vec<&PathBuf>)> =
			batch_groups.into_values().collect();
		let workers = rayon::current_num_threads().max(1);
		groups
			.into_par_iter()
			.map(|(fmt, group)| {
				if fmt.batch_is_parallel() {
					group
						.chunks(PARALLEL_BATCH_SIZE)
						.map(|chunk| {
							format_parallel_batch_chunk(
								fmt, chunk, check, debug,
							)
						})
						.fold(FormatStats::default(), FormatStats::merge)
				} else {
					let chunk_size =
						group.len().div_ceil(workers).clamp(1, BATCH_SIZE);
					group
						.par_chunks(chunk_size)
						.map(|chunk| format_batch_chunk(fmt, chunk, check, debug))
						.reduce(FormatStats::default, FormatStats::merge)
				}
			})
			.reduce(FormatStats::default, FormatStats::merge)
	};

	let run_others = || {
		let next = AtomicUsize::new(0);
		let workers = rayon::current_num_threads()
			.max(1)
			.min(sized_others.len());
		(0..workers)
			.into_par_iter()
			.with_max_len(1)
			.map(|_| {
				let mut stats = FormatStats::default();
				loop {
					let idx = next.fetch_add(1, Ordering::Relaxed);
					let Some((file, fmt, _)) = sized_others.get(idx) else {
						break;
					};
					let result = format_file_with_formatter(file, *fmt, check)
						.map_err(|e| e.to_string());
					record(&mut stats, file, result, debug);
				}
				stats
			})
			.reduce(FormatStats::default, FormatStats::merge)
	};

	let (batched_stats, other_stats) = if !has_batched {
		(FormatStats::default(), run_others())
	} else if sized_others.is_empty() {
		(run_batched(), FormatStats::default())
	} else {
		rayon::join(run_batched, run_others)
	};

	pre_stats.merge(batched_stats).merge(other_stats)
}

/// Format a chunk of same-language files with a single batch invocation
fn format_batch_chunk(
	fmt: &dyn Formatter,
	files: &[&PathBuf],
	check: bool,
	debug: bool,
) -> FormatStats {
	let mut stats = FormatStats::default();
	let mut contents: Vec<String> = Vec::with_capacity(files.len());
	let mut kept: Vec<&PathBuf> = Vec::with_capacity(files.len());

	for file in files {
		match fs::read_to_string(file) {
			Ok(content) => {
				contents.push(content);
				kept.push(file);
			}
			Err(e) => record(&mut stats, file, Err(e.to_string()), debug),
		}
	}

	if contents.is_empty() {
		return stats;
	}

	let inputs: Vec<(&str, &Path)> = contents
		.iter()
		.zip(&kept)
		.map(|(content, file)| (content.as_str(), file.as_path()))
		.collect();
	for ((file, original), formatted) in kept
		.iter()
		.zip(&contents)
		.zip(fmt.format_batch_with_paths(&inputs))
	{
		let result = formatted
			.map_err(|e| format!("{}: {}", file.display(), e))
			.and_then(|formatted| {
				let changed = formatted != *original;
				if changed && !check {
					fs::write(file, formatted)
						.map_err(|e| format!("{}: {}", file.display(), e))?;
				}
				Ok(changed)
			});
		record(&mut stats, file, result, debug);
	}

	stats
}

/// Format a large chunk of same-language files for a formatter whose
/// `format_batch` already parallelizes internally: read files in parallel,
/// perform a single batch call, and compare/write results in parallel.
fn format_parallel_batch_chunk(
	fmt: &dyn Formatter,
	files: &[&PathBuf],
	check: bool,
	debug: bool,
) -> FormatStats {
	let reads: Vec<(&PathBuf, std::io::Result<String>)> = files
		.par_iter()
		.map(|&file| (file, fs::read_to_string(file)))
		.collect();

	let mut stats = FormatStats::default();
	let mut contents: Vec<String> = Vec::with_capacity(files.len());
	let mut kept: Vec<&PathBuf> = Vec::with_capacity(files.len());

	for (file, read_res) in reads {
		match read_res {
			Ok(content) => {
				contents.push(content);
				kept.push(file);
			}
			Err(e) => record(&mut stats, file, Err(e.to_string()), debug),
		}
	}

	if contents.is_empty() {
		return stats;
	}

	let inputs: Vec<(&str, &Path)> = contents
		.iter()
		.zip(&kept)
		.map(|(content, file)| (content.as_str(), file.as_path()))
		.collect();
	let formatted_all = fmt.format_batch_with_paths(&inputs);

	let write_stats = kept
		.par_iter()
		.zip(contents.par_iter())
		.zip(formatted_all.into_par_iter())
		.fold(FormatStats::default, |mut local, ((file, original), formatted)| {
			let result = formatted
				.map_err(|e| format!("{}: {}", file.display(), e))
				.and_then(|formatted| {
					let changed = formatted != *original;
					if changed && !check {
						fs::write(file, formatted)
							.map_err(|e| format!("{}: {}", file.display(), e))?;
					}
					Ok(changed)
				});
			record(&mut local, file, result, debug);
			local
		})
		.reduce(FormatStats::default, FormatStats::merge);

	stats.merge(write_stats)
}

/// Format a single file using an already-resolved `Formatter`
fn format_file_with_formatter(
	file_path: &Path,
	formatter: Option<&'static dyn Formatter>,
	check: bool,
) -> anyhow::Result<bool> {
	let content = fs::read_to_string(file_path)?;

	let formatted = match formatter {
		Some(fmt) => fmt
			.format(&content, file_path)
			.map_err(|e| anyhow::anyhow!("{}: {}", file_path.display(), e))?,
		None => anyhow::bail!("{}: Unknown file type", file_path.display()),
	};

	if formatted != content {
		if !check {
			fs::write(file_path, formatted)?;
		}
		Ok(true)
	} else {
		Ok(false)
	}
}

/// Format a single file based on registry lookup
/// Returns true if the file was changed (or would be changed in check mode)
#[cfg(test)]
pub fn format_file(file_path: &Path, check: bool) -> anyhow::Result<bool> {
	let formatter = match registry().resolve_path(file_path) {
		ResolveOutcome::Unique(_, fmt) => Some(fmt),
		ResolveOutcome::NeedsContent => {
			let prefix = read_prefix(file_path, DISAMBIGUATION_PREFIX_BYTES)
				.unwrap_or_default();
			registry()
				.resolve_with_content(file_path, &prefix)
				.map(|(_, fmt)| fmt)
		}
		ResolveOutcome::None => None,
	};
	format_file_with_formatter(file_path, formatter, check)
}

/// Format content string via registry lookup
#[cfg(test)]
fn format_content(content: &str, path: &str) -> Result<String, String> {
	let path = Path::new(path);
	match registry().resolve_with_content(path, content) {
		Some((_, fmt)) => fmt.format(content, path),
		None => Err("Unknown file type".to_string()),
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::fs;
	use tempfile::TempDir;

	#[test]
	fn test_format_file_no_change() {
		let temp_dir = TempDir::new().unwrap();
		let file_path = temp_dir.path().join("test.json");
		fs::write(&file_path, "{}").unwrap();

		let result = format_file(&file_path, false);

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_file_with_changes() {
		let temp_dir = TempDir::new().unwrap();
		let file_path = temp_dir.path().join("test.json");
		fs::write(&file_path, r#"{"key":   "value"}"#).unwrap();

		let result = format_file(&file_path, false);

		assert!(result.is_ok());
		assert!(result.unwrap());
	}

	#[test]
	fn test_format_file_check_mode() {
		let temp_dir = TempDir::new().unwrap();
		let file_path = temp_dir.path().join("test.json");
		fs::write(&file_path, r#"{"key":   "value"}"#).unwrap();
		let original_content = fs::read_to_string(&file_path).unwrap();

		let result = format_file(&file_path, true);

		assert!(result.is_ok());
		assert!(result.unwrap());
		let after_content = fs::read_to_string(&file_path).unwrap();
		assert_eq!(original_content, after_content);
	}

	#[test]
	fn test_format_file_nonexistent() {
		let file_path = PathBuf::from("/nonexistent/path/file.json");

		let result = format_file(&file_path, false);

		assert!(result.is_err());
	}

	#[test]
	fn test_format_file_unknown_type() {
		let temp_dir = TempDir::new().unwrap();
		let file_path = temp_dir.path().join("test.xyz");
		fs::write(&file_path, "content").unwrap();

		let result = format_file(&file_path, false);

		assert!(result.is_err());
		assert!(result
			.unwrap_err()
			.to_string()
			.contains("Unknown file type"));
	}

	#[test]
	fn test_format_content_json() {
		let content = r#"{"key":   "value"}"#;
		let result = format_content(content, "test.json");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("{"));
		assert!(formatted.contains("}"));
	}

	#[test]
	fn test_format_content_toml() {
		let content = "key=\"value\"";
		let result = format_content(content, "test.toml");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("key"));
		assert!(formatted.contains("value"));
	}

	#[test]
	fn test_format_content_rust() {
		let content = "fn main() {}";
		let result = format_content(content, "test.rs");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("fn main()"));
	}

	#[test]
	fn test_format_content_python() {
		let content = "x=1";
		let result = format_content(content, "test.py");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("x = 1"));
	}

	#[test]
	fn test_format_content_lua() {
		let content = "x=1";
		let result = format_content(content, "test.lua");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("x = 1"));
	}

	#[test]
	fn test_format_content_shell() {
		let content = "echo hello";
		let result = format_content(content, "test.sh");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("echo"));
		assert!(formatted.contains("hello"));
	}

	#[test]
	fn test_format_content_go() {
		let content = "package main";
		let result = format_content(content, "test.go");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("package main"));
	}

	#[test]
	fn test_format_content_zig() {
		let content = "const x = 1;";
		let result = format_content(content, "test.zig");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("const x = 1"));
	}

	#[test]
	fn test_format_content_xml() {
		let content = "<root><item/></root>";
		let result = format_content(content, "test.xml");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("<root>"));
		assert!(formatted.contains("</root>"));
	}

	#[test]
	fn test_format_content_sql() {
		let content = "SELECT 1;";
		let result = format_content(content, "test.sql");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("SELECT"));
	}

	#[test]
	fn test_format_content_dockerfile() {
		let content = "FROM alpine\nRUN echo hi";
		let result = format_content(content, "Dockerfile");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("FROM alpine"));
	}

	#[test]
	fn test_format_content_hcl() {
		let content = "resource \"test\" \"name\" {}";
		let result = format_content(content, "test.hcl");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_php() {
		let content = "<?php echo 'hello'; ?>";
		let result = format_content(content, "test.php");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("<?php"));
	}

	#[test]
	fn test_format_content_ruby() {
		let content = "x = 1";
		let result = format_content(content, "test.rb");

		assert!(result.is_ok());
		let formatted = result.unwrap();
		assert!(formatted.contains("x = 1"));
	}

	#[test]
	fn test_format_content_dart() {
		let content = "void main(){print('hello');}";
		let result = format_content(content, "test.dart");

		assert!(result.is_ok(), "dart formatting failed: {:?}", result);
		let formatted = result.unwrap();
		assert!(formatted.contains("print('hello')"), "Output: {formatted}");
	}

	#[test]
	fn test_format_content_swift() {
		let content = "func f()->Int{return 42}";
		let result = format_content(content, "test.swift");

		assert!(result.is_ok(), "swift formatting failed: {:?}", result);
		let formatted = result.unwrap();
		assert!(formatted.contains("return 42"), "Output: {formatted}");
	}

	#[test]
	fn test_format_content_yaml() {
		let content = "key: value";
		let result = format_content(content, "test.yaml");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_markdown() {
		let content = "# Hello";
		let result = format_content(content, "test.md");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_mdx() {
		let content = "+++\ntitle=\"Hello\"\n+++\n\nimport Foo from './foo'\n\n#   Hello <Badge   variant='ok'>new</Badge>\n\n<Callout   type=\"info\">\n\n-   item {1+2}\n\n</Callout>\n";
		let formatted = format_content(content, "doc.mdx").unwrap();
		assert!(formatted.contains("title = \"Hello\""), "{formatted}");
		assert!(formatted.contains("import Foo from \"./foo\";"), "{formatted}");
		assert!(
			formatted.contains("# Hello <Badge variant=\"ok\">new</Badge>"),
			"{formatted}"
		);
		assert!(formatted.contains("- item {1 + 2}"), "{formatted}");
		let second = format_content(&formatted, "doc.mdx").unwrap();
		assert_eq!(formatted, second);
	}

	#[test]
	fn test_format_content_css() {
		let content = "a{color:red}";
		let result = format_content(content, "test.css");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_javascript() {
		let content = "const x=1;";
		let result = format_content(content, "test.js");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_typescript() {
		let content = "const x: number = 1;";
		let result = format_content(content, "test.ts");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_jsx() {
		let content = "const el = <div />;";
		let result = format_content(content, "test.jsx");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_tsx() {
		let content = "const el = <div />;";
		let result = format_content(content, "test.tsx");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_html() {
		let content = "<html><body>Hi</body></html>";
		let result = format_content(content, "test.html");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_vue() {
		let content = "<template><div   :class=\"{active:ok}\">{{msg}}</div></template>\n<script setup lang=\"ts\">const msg:string='hi'</script>\n<style scoped lang=\"scss\">.box{color:red;}</style>\n";
		let formatted = format_content(content, "test.vue").unwrap();
		assert!(formatted.contains("const msg: string = \"hi\";"), "{formatted}");
		assert!(formatted.contains("color: red;"), "{formatted}");
		let second = format_content(&formatted, "test.vue").unwrap();
		assert_eq!(formatted, second);
		assert!(format_content("<template><div><span></div></template>", "bad.vue").is_err());
	}

	#[test]
	fn test_format_content_svelte() {
		let content = "<script lang=\"ts\">let count:number=0</script>\n{#if count>0}<p>{count}</p>{/if}\n<style>p{color:blue}</style>\n";
		let formatted = format_content(content, "test.svelte").unwrap();
		assert!(formatted.contains("let count: number = 0;"), "{formatted}");
		assert!(formatted.contains("{#if count > 0}"), "{formatted}");
		assert!(formatted.contains("color: blue;"), "{formatted}");
		let second = format_content(&formatted, "test.svelte").unwrap();
		assert_eq!(formatted, second);
		assert!(format_content("{#if ok}<p>unclosed</p>", "bad.svelte").is_err());
	}

	#[test]
	fn test_format_content_astro() {
		let content = "---\nconst title:string='Hello'\n---\n<main><h1>{title}</h1></main>\n<script>const x=1+2</script>\n<style>h1{color:red}</style>\n";
		let formatted = format_content(content, "test.astro").unwrap();
		assert!(formatted.contains("const title: string = \"Hello\";"), "{formatted}");
		assert!(formatted.contains("const x = 1 + 2;"), "{formatted}");
		assert!(formatted.contains("color: red;"), "{formatted}");
		let second = format_content(&formatted, "test.astro").unwrap();
		assert_eq!(formatted, second);
		assert!(format_content("---\nconst x = ;\n---\n<div>bad</div>", "bad.astro").is_err());
	}

	#[test]
	fn test_format_content_graphql() {
		let content = "query { field }";
		let result = format_content(content, "test.graphql");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_c() {
		let content = "int main() { return 0; }";
		let result = format_content(content, "test.c");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_cpp() {
		let content = "int main() { return 0; }";
		let result = format_content(content, "test.cpp");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_csharp() {
		let content = "class Test {}";
		let result = format_content(content, "test.cs");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_java() {
		let content = "public class Test {}";
		let result = format_content(content, "test.java");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_objective_c() {
		let content =
			"#import <Foundation/Foundation.h>\n@interface Foo : NSObject\n@end\n";
		let result = format_content(content, "test.m");

		assert!(result.is_ok(), "Objective-C failed: {:?}", result);
	}

	#[test]
	fn test_format_content_verilog_and_fail_closed_disambiguation() {
		let verilog =
			"module top(input wire a,output wire b);assign b=a;endmodule\n";
		let formatted = format_content(verilog, "top.v").unwrap();
		assert!(formatted.contains("assign b = a;"), "{formatted}");

		// Coq/Rocq, V, and inconclusive .v fail closed
		assert!(format_content(
			"Require Import Arith.\nProof. reflexivity. Qed.\n",
			"proof.v"
		)
		.is_err());
		assert!(format_content(
			"module main\nfn main() {\n\tprintln('hi')\n}\n",
			"main.v"
		)
		.is_err());
		assert!(format_content("// inconclusive\n", "ambig.v").is_err());

		// Modeline overrides
		assert!(format_content(
			"// vim: ft=verilog\nmodule m;endmodule\n",
			"hint.v"
		)
		.is_ok());
		assert!(format_content(
			"// vim: ft=coq\nmodule top(input wire a);endmodule\n",
			"override.v"
		)
		.is_err());

		// MATLAB and inconclusive .m fail closed; modeline overrides
		assert!(format_content(
			"% MATLAB\nfunction y = f(x)\n  y = x + 1;\nend\n",
			"calc.m"
		)
		.is_err());
		assert!(format_content("int main() { return 0; }\n", "plain.m").is_err());
		assert!(format_content(
			"// vim: ft=objc\nint main(){return 0;}\n",
			"hint.m"
		)
		.is_ok());
	}

	#[test]
	fn test_format_files_skips_unmatched_ambiguous_files_without_error() {
		let temp_dir = TempDir::new().unwrap();

		let verilog_path = temp_dir.path().join("top.v");
		let coq_path = temp_dir.path().join("proof.v");
		let ambig_v_path = temp_dir.path().join("ambig.v");
		let modeline_v_path = temp_dir.path().join("modeline.v");
		let objc_path = temp_dir.path().join("App.m");
		let matlab_path = temp_dir.path().join("calc.m");
		let ambig_m_path = temp_dir.path().join("plain.m");
		let modeline_m_path = temp_dir.path().join("modeline.m");

		let coq_src = "Require Import Arith.\nTheorem t : 1=1. Proof. reflexivity. Qed.\n";
		let ambig_v_src = "// inconclusive\nx=1;\n";
		let matlab_src = "% MATLAB\nfunction y=f(x)\ny=x+1;\nend\n";
		let ambig_m_src = "int main(){return 0;}\n";

		fs::write(
			&verilog_path,
			"module top(input wire a,output wire b);assign b=a;endmodule\n",
		)
		.unwrap();
		fs::write(&coq_path, coq_src).unwrap();
		fs::write(&ambig_v_path, ambig_v_src).unwrap();
		fs::write(&modeline_v_path, "// vim: ft=verilog\nmodule m;assign a=b;endmodule\n")
			.unwrap();
		fs::write(
			&objc_path,
			"#import <Foundation/Foundation.h>\n@interface App:NSObject\n@end\n",
		)
		.unwrap();
		fs::write(&matlab_path, matlab_src).unwrap();
		fs::write(&ambig_m_path, ambig_m_src).unwrap();
		fs::write(&modeline_m_path, "// vim: ft=objc\nint main(){return 0;}\n")
			.unwrap();

		let files = vec![
			verilog_path.clone(),
			coq_path.clone(),
			ambig_v_path.clone(),
			modeline_v_path.clone(),
			objc_path.clone(),
			matlab_path.clone(),
			ambig_m_path.clone(),
			modeline_m_path.clone(),
		];

		let stats = format_files(&files, false, false);
		assert!(stats.errors.is_empty(), "unexpected errors: {:?}", stats.errors);
		assert_eq!(stats.formatted + stats.unchanged, 4);

		// Accepted files were formatted
		assert!(fs::read_to_string(&verilog_path)
			.unwrap()
			.contains("assign b = a;"));
		assert!(fs::read_to_string(&modeline_v_path)
			.unwrap()
			.contains("assign a = b;"));
		assert!(fs::read_to_string(&objc_path)
			.unwrap()
			.contains("@interface App : NSObject"));
		assert!(fs::read_to_string(&modeline_m_path)
			.unwrap()
			.contains("return 0;"));

		// Declined / inconclusive files were skipped untouched
		assert_eq!(fs::read_to_string(&coq_path).unwrap(), coq_src);
		assert_eq!(fs::read_to_string(&ambig_v_path).unwrap(), ambig_v_src);
		assert_eq!(fs::read_to_string(&matlab_path).unwrap(), matlab_src);
		assert_eq!(fs::read_to_string(&ambig_m_path).unwrap(), ambig_m_src);
	}

	#[test]
	fn test_format_content_protobuf() {
		let content = "syntax = \"proto3\";";
		let result = format_content(content, "test.proto");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_unknown() {
		let content = "anything";
		let result = format_content(content, "test.xyz");

		assert!(result.is_err());
		assert_eq!(result.unwrap_err(), "Unknown file type");
	}

	#[test]
	fn test_format_content_jsonc() {
		let content = "{\"key\": \"value\" // comment\n}";
		let result = format_content(content, "test.jsonc");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_scss() {
		let content = "a { color: red; }";
		let result = format_content(content, "test.scss");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_less() {
		let content = "a { color: red; }";
		let result = format_content(content, "test.less");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_sass() {
		let content = "a\n  color: red";
		let result = format_content(content, "test.sass");

		assert!(result.is_ok());
	}

	#[test]
	fn test_format_content_jupyter_python_and_markdown() {
		let notebook = r##"{
  "cells": [
    {
      "cell_type": "markdown",
      "metadata": {},
      "source": [
        "#   Title\n",
        "\n",
        "*  item"
      ]
    },
    {
      "cell_type": "code",
      "execution_count": null,
      "metadata": {},
      "outputs": [],
      "source": [
        "x=1+2\n",
        "def f( a , b ): return a+b"
      ]
    }
  ],
  "metadata": {
    "kernelspec": {
      "display_name": "Python 3",
      "language": "python",
      "name": "python3"
    },
    "language_info": {
      "name": "python"
    }
  },
  "nbformat": 4,
  "nbformat_minor": 5
}
"##;
		let formatted = format_content(notebook, "notebook.ipynb").unwrap();
		assert!(formatted.contains("x = 1 + 2"), "{formatted}");
		assert!(formatted.contains("def f(a, b):"), "{formatted}");
	}

	#[test]
	fn test_format_files_rust_mixed_editions_workspace() {
		let root = TempDir::new().unwrap();
		fs::write(
			root.path().join("Cargo.toml"),
			"[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nedition = \"2024\"\n",
		)
		.unwrap();

		let crate_2021 = root.path().join("crates/old");
		fs::create_dir_all(crate_2021.join("src")).unwrap();
		fs::write(
			crate_2021.join("Cargo.toml"),
			"[package]\nname = \"old\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
		)
		.unwrap();
		let file_2021 = crate_2021.join("src/lib.rs");
		fs::write(&file_2021, "fn old(){let gen=1;let _=gen;}").unwrap();

		let crate_2024 = root.path().join("crates/modern");
		fs::create_dir_all(crate_2024.join("src")).unwrap();
		fs::write(
			crate_2024.join("Cargo.toml"),
			"[package]\nname = \"modern\"\nversion = \"0.1.0\"\nedition.workspace = true\n",
		)
		.unwrap();
		let file_2024 = crate_2024.join("src/lib.rs");
		fs::write(
			&file_2024,
			"fn modern(a:Option<i32>){if let Some(x)=a&&x>0{}}",
		)
		.unwrap();

		let stats =
			format_files(&[file_2021.clone(), file_2024.clone()], false, false);
		assert!(
			stats.errors.is_empty(),
			"unexpected errors: {:?}",
			stats.errors
		);
		assert_eq!(stats.formatted, 2);

		let content_2021 = fs::read_to_string(&file_2021).unwrap();
		let content_2024 = fs::read_to_string(&file_2024).unwrap();
		assert!(content_2021.contains("let gen = 1;"), "{content_2021}");
		assert!(
			content_2024.contains("if let Some(x) = a"),
			"{content_2024}"
		);
		assert!(content_2024.contains("&& x > 0"), "{content_2024}");
	}

	#[test]
	fn test_format_files_goffi_batch_error_isolation() {
		let temp_dir = TempDir::new().unwrap();

		let good_go = temp_dir.path().join("good.go");
		let bad_go = temp_dir.path().join("bad.go");
		let clean_go = temp_dir.path().join("clean.go");
		let good_sh = temp_dir.path().join("good.sh");
		let bad_sh = temp_dir.path().join("bad.sh");
		let good_tf = temp_dir.path().join("good.tf");
		let bad_tf = temp_dir.path().join("bad.tf");

		fs::write(&good_go, "package main\nfunc main(){}\n").unwrap();
		fs::write(&bad_go, "package main\nfunc (((\n").unwrap();
		fs::write(&clean_go, "package clean\n\nvar x = 1\n").unwrap();
		fs::write(&good_sh, "echo   \"hi\"\n").unwrap();
		fs::write(&bad_sh, "if true; then\n").unwrap();
		fs::write(&good_tf, "a=\"b\"\n").unwrap();
		fs::write(&bad_tf, "resource \"x\" { a =\n").unwrap();

		let files = vec![
			good_go.clone(),
			bad_go.clone(),
			clean_go.clone(),
			good_sh.clone(),
			bad_sh.clone(),
			good_tf.clone(),
			bad_tf.clone(),
		];

		let stats = format_files(&files, false, false);
		assert_eq!(stats.formatted, 3, "errors: {:?}", stats.errors);
		assert_eq!(stats.unchanged, 1);
		assert_eq!(stats.errors.len(), 3, "errors: {:?}", stats.errors);

		assert_eq!(
			fs::read_to_string(&good_go).unwrap(),
			"package main\n\nfunc main() {}\n"
		);
		assert_eq!(
			fs::read_to_string(&bad_go).unwrap(),
			"package main\nfunc (((\n"
		);
		assert_eq!(fs::read_to_string(&good_sh).unwrap(), "echo \"hi\"\n");
		assert_eq!(fs::read_to_string(&good_tf).unwrap(), "a = \"b\"\n");
	}
}

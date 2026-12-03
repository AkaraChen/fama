//! Clang-format WASM-based formatter for C/C++/Objective-C/Java/Protobuf/C#
//!
//! This formatter uses a standalone WASM module compiled from clang-format
//! and runs it via wasmtime (Cranelift JIT). clang-format execution is
//! compute-intensive work that repeats for every file, which makes a JIT
//! runtime the right fit; measured 13x faster per file than the wasmi
//! interpreter this crate used previously.

mod chunker;

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use fama_common::{Formatter, IndentStyle, CONFIG};
use rayon::prelude::*;
use wasmtime::{
	Caller, Engine, Linker, Memory, Module, Store, StoreLimits,
	StoreLimitsBuilder, TypedFunc,
};

/// Zstd-compressed embedded clang-format WASM binary
const CLANG_FORMAT_WASM_ZST: &[u8] =
	include_bytes!("../wasm/clang-format.wasm.zst");

const ARTIFACT_PREFIX: &str = "clang-format";

/// Compile-time sha256 prefix of `wasm/clang-format.wasm.zst`; binds precompiled
/// artifacts to the exact module with zero runtime decompression or hashing.
fn artifact_hash() -> &'static str {
	env!("CLANG_FORMAT_WASM_HASH")
}

fn decompress_wasm() -> Cow<'static, [u8]> {
	Cow::Owned(
		fama_wasm::decompress_zstd(CLANG_FORMAT_WASM_ZST)
			.expect("failed to decompress clang-format module"),
	)
}

/// Generate clang-format style configuration based on fama's FormatConfig
fn generate_style_config() -> String {
	let use_tab = matches!(CONFIG.indent_style, IndentStyle::Tabs);
	let indent_width = CONFIG.indent_width;
	let column_limit = CONFIG.line_width;

	// YAML-style inline config for clang-format
	format!(
		"{{BasedOnStyle: LLVM, \
		UseTab: {}, \
		IndentWidth: {}, \
		TabWidth: {}, \
		ColumnLimit: {}}}",
		if use_tab { "Always" } else { "Never" },
		indent_width,
		indent_width,
		column_limit,
	)
}

/// Maximum captured stderr bytes per formatting call (for diagnostics on trap).
const MAX_STDERR_BYTES: usize = 4096;

/// Upper bound on linear memory growth per WASM instance (1 GiB). Prevents a
/// pathological input from growing across multiple rayon workers and exhausting
/// host RAM.
const MAX_INSTANCE_MEMORY_BYTES: usize = 1024 * 1024 * 1024;

/// Linear memory high-water mark above which a thread-local WASM instance is
/// dropped after finishing a file so its pages are returned to the OS.
const MAX_RETAINED_MEMORY_BYTES: usize = 128 * 1024 * 1024;

/// Store context for the WASM instance
struct StoreCtx {
	memory: Option<Memory>,
	stderr: Vec<u8>,
	limits: StoreLimits,
}

impl StoreCtx {
	fn new() -> Self {
		Self {
			memory: None,
			stderr: Vec::new(),
			limits: StoreLimitsBuilder::new()
				.memory_size(MAX_INSTANCE_MEMORY_BYTES)
				.build(),
		}
	}

	fn clear_stderr(&mut self) {
		self.stderr.clear();
	}

	fn stderr_summary(&self) -> Option<String> {
		let text = String::from_utf8_lossy(&self.stderr);
		let trimmed = text.trim();
		if trimmed.is_empty() {
			None
		} else {
			Some(trimmed.to_string())
		}
	}
}

// Counter of instance creations on this thread, for asserting reuse in tests
#[cfg(test)]
thread_local! {
	static INSTANCE_CREATIONS: std::cell::Cell<usize> =
		const { std::cell::Cell::new(0) };
}

struct CachedInstance {
	engine: Engine,
	module: Module,
	linker: Linker<StoreCtx>,
}

static CACHED_MODULE: OnceLock<CachedInstance> = OnceLock::new();

fn get_cached_module() -> &'static CachedInstance {
	CACHED_MODULE.get_or_init(|| {
		let engine = Engine::new(&fama_wasm::default_engine_config())
			.expect("Failed to create wasmtime engine");
		let mut linker: Linker<StoreCtx> = Linker::new(&engine);
		define_imports(&mut linker)
			.expect("Failed to register clang-format WASI imports");

		// Prefer a precompiled artifact (shipped with releases or cached by
		// a previous run): deserializing takes milliseconds versus ~1.5s to
		// compile the 2.7MB module with Cranelift
		let module = fama_wasm::load_or_compile(
			&engine,
			ARTIFACT_PREFIX,
			artifact_hash(),
			decompress_wasm,
		)
		.expect("Failed to compile WASM module");

		CachedInstance {
			engine,
			module,
			linker,
		}
	})
}

/// The WASM module's imports. clang-format only touches WASI for stdio and
/// filesystem access, which never happens on the success path (results come
/// back through linear memory), so every host function is a stub.
fn define_imports(linker: &mut Linker<StoreCtx>) -> Result<(), String> {
	// wasi_snapshot_preview1
	linker
		.func_wrap("wasi_snapshot_preview1", "proc_exit", proc_exit)
		.map_err(|e| format!("Failed to add proc_exit: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "fd_close", fd1)
		.map_err(|e| format!("Failed to add fd_close: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "fd_write", fd_write)
		.map_err(|e| format!("Failed to add fd_write: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "fd_read", fd4)
		.map_err(|e| format!("Failed to add fd_read: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "fd_pread", fd_pread)
		.map_err(|e| format!("Failed to add fd_pread: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "fd_seek", fd_seek)
		.map_err(|e| format!("Failed to add fd_seek: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "fd_fdstat_get", fd2)
		.map_err(|e| format!("Failed to add fd_fdstat_get: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "environ_get", fd2)
		.map_err(|e| format!("Failed to add environ_get: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "environ_sizes_get", fd2)
		.map_err(|e| format!("Failed to add environ_sizes_get: {}", e))?;
	linker
		.func_wrap("wasi_snapshot_preview1", "clock_time_get", clock_time_get)
		.map_err(|e| format!("Failed to add clock_time_get: {}", e))?;

	// Emscripten runtime hooks
	linker
		.func_wrap("env", "emscripten_notify_memory_growth", |_: i32| {})
		.map_err(|e| {
			format!("Failed to add emscripten_notify_memory_growth: {}", e)
		})?;
	linker
		.func_wrap("env", "__syscall_getcwd", fd2)
		.map_err(|e| format!("Failed to add __syscall_getcwd: {}", e))?;
	linker
		.func_wrap("env", "__syscall_chdir", fd1)
		.map_err(|e| format!("Failed to add __syscall_chdir: {}", e))?;
	linker
		.func_wrap("env", "__syscall_faccessat", fd4)
		.map_err(|e| format!("Failed to add __syscall_faccessat: {}", e))?;
	linker
		.func_wrap("env", "__syscall_statfs64", fd3)
		.map_err(|e| format!("Failed to add __syscall_statfs64: {}", e))?;
	linker
		.func_wrap("env", "__syscall_unlinkat", fd3)
		.map_err(|e| format!("Failed to add __syscall_unlinkat: {}", e))?;
	linker
		.func_wrap("env", "__syscall_readlinkat", fd4)
		.map_err(|e| format!("Failed to add __syscall_readlinkat: {}", e))?;
	linker
		.func_wrap("env", "__syscall_getdents64", fd3)
		.map_err(|e| format!("Failed to add __syscall_getdents64: {}", e))?;

	Ok(())
}

fn fd_write(
	mut caller: Caller<'_, StoreCtx>,
	fd: i32,
	iovs: i32,
	iovs_len: i32,
	nwritten: i32,
) -> i32 {
	// Only handle stdout/stderr; other file descriptors fail with EBADF (-1).
	if fd != 1 && fd != 2 {
		return -1;
	}
	let Some(memory) = caller.data().memory else {
		return -1;
	};
	let mut total: u32 = 0;
	for i in 0..iovs_len.max(0) {
		let base = (iovs as usize).saturating_add((i as usize) * 8);
		let mut hdr = [0u8; 8];
		if memory.read(&caller, base, &mut hdr).is_err() {
			return -1;
		}
		let ptr = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
		let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
		if fd == 2 && len > 0 {
			let remaining =
				MAX_STDERR_BYTES.saturating_sub(caller.data().stderr.len());
			let capture = len.min(remaining);
			if capture > 0 {
				let mut buf = vec![0u8; capture];
				if memory.read(&caller, ptr, &mut buf).is_ok() {
					caller.data_mut().stderr.extend_from_slice(&buf);
				}
			}
		}
		total = total.saturating_add(len as u32);
	}
	let _ = memory.write(&mut caller, nwritten as usize, &total.to_le_bytes());
	0
}

fn proc_exit(code: i32) -> wasmtime::Result<()> {
	wasmtime::bail!("proc_exit({code}) called")
}

fn fd1(_a: i32) -> i32 {
	-1
}

fn fd2(_a: i32, _b: i32) -> i32 {
	-1
}

fn fd3(_a: i32, _b: i32, _c: i32) -> i32 {
	-1
}

fn fd4(_a: i32, _b: i32, _c: i32, _d: i32) -> i32 {
	-1
}

fn fd_pread(_a: i32, _b: i32, _c: i32, _d: i64, _e: i32) -> i32 {
	-1
}

fn fd_seek(_a: i32, _b: i64, _c: i32, _d: i32) -> i32 {
	-1
}

fn clock_time_get(_a: i32, _b: i64, _c: i32) -> i32 {
	-1
}

/// A fully initialized WASM instance ready to format files.
///
/// The WASM side keeps a global `ClangFormat` formatter and frees the previous
/// result at the start of every `wasm_format` call, so one instance can serve
/// any number of files sequentially.
struct ReusableInstance {
	store: Store<StoreCtx>,
	memory: Memory,
	malloc: TypedFunc<i32, i32>,
	free: TypedFunc<i32, ()>,
	wasm_format: TypedFunc<(i32, i32, i32, i32), i32>,
	get_result_ptr: TypedFunc<(), i32>,
	get_result_len: TypedFunc<(), i32>,
	free_result: TypedFunc<(), ()>,
}

thread_local! {
	/// Per-thread instance pool (wasmtime's `Store` is `Send` but not `Sync`).
	/// Reusing an instance across files skips instantiation and the Emscripten
	/// runtime start for every file after the first one on each rayon worker.
	static INSTANCE: RefCell<Option<ReusableInstance>> =
		const { RefCell::new(None) };
}

/// Run `f` with a reusable per-thread instance.
///
/// The instance is kept for future calls on success. On error it is dropped,
/// so the next call starts from a fresh instance instead of a poisoned one.
fn with_reused_instance<R>(
	f: impl FnOnce(&mut ReusableInstance) -> Result<R, String>,
) -> Result<R, String> {
	INSTANCE.with(|slot| {
		let mut slot = slot.borrow_mut();

		let mut reusable = match slot.take() {
			Some(reusable) => Some(reusable),
			None => {
				#[cfg(test)]
				INSTANCE_CREATIONS.with(|count| count.set(count.get() + 1));
				match create_instance() {
					Ok(instance) => Some(instance),
					Err(e) => return Err(e),
				}
			}
		};

		let result = f(reusable.as_mut().unwrap());
		if result.is_ok() {
			if let Some(inst) = reusable.take() {
				// Release instances whose linear memory grew unusually large
				// so worker threads do not pin hundreds of MiB permanently.
				if inst.memory.data_size(&inst.store)
					<= MAX_RETAINED_MEMORY_BYTES
				{
					*slot = Some(inst);
				}
			}
		}
		result
	})
}

/// Create a new store and instance for formatting
fn create_instance() -> Result<ReusableInstance, String> {
	let cached = get_cached_module();

	let mut store = Store::new(&cached.engine, StoreCtx::new());
	store.limiter(|ctx| &mut ctx.limits);

	// Instantiate the module (the start function runs automatically)
	let instance = cached
		.linker
		.instantiate(&mut store, &cached.module)
		.map_err(|e| format!("Failed to instantiate module: {}", e))?;
	let memory = instance
		.get_memory(&mut store, "memory")
		.ok_or_else(|| "Failed to get memory export".to_string())?;
	store.data_mut().memory = Some(memory);

	macro_rules! typed {
		($name:literal, $params:ty => $results:ty) => {
			instance
				.get_typed_func::<$params, $results>(&mut store, $name)
				.map_err(|e| format!("Failed to get {}: {}", $name, e))?
		};
	}

	let init: TypedFunc<(), ()> = typed!("wasm_init", () => ());
	let set_style: TypedFunc<(i32, i32), i32> =
		typed!("wasm_set_style", (i32, i32) => i32);
	let malloc: TypedFunc<i32, i32> = typed!("malloc", i32 => i32);
	let free: TypedFunc<i32, ()> = typed!("free", i32 => ());
	let wasm_format: TypedFunc<(i32, i32, i32, i32), i32> =
		typed!("wasm_format", (i32, i32, i32, i32) => i32);
	let get_result_ptr: TypedFunc<(), i32> =
		typed!("wasm_get_result_ptr", () => i32);
	let get_result_len: TypedFunc<(), i32> =
		typed!("wasm_get_result_len", () => i32);
	let free_result: TypedFunc<(), ()> = typed!("wasm_free_result", () => ());

	init.call(&mut store, ())
		.map_err(|e| format!("Failed to call wasm_init: {}", e))?;

	let mut reusable = ReusableInstance {
		store,
		memory,
		malloc,
		free,
		wasm_format,
		get_result_ptr,
		get_result_len,
		free_result,
	};

	// Set formatting style based on fama config
	let style = generate_style_config();
	let style_ptr = write_string_to_memory(&mut reusable, &style)?;
	let style_len = style.len() as i32;

	reusable.set_style_and_free(style_ptr, style_len, set_style)?;

	Ok(reusable)
}

impl ReusableInstance {
	fn set_style_and_free(
		&mut self,
		style_ptr: i32,
		style_len: i32,
		set_style: TypedFunc<(i32, i32), i32>,
	) -> Result<(), String> {
		set_style
			.call(&mut self.store, (style_ptr, style_len))
			.map_err(|e| format!("Failed to set style: {}", e))?;
		self.free
			.call(&mut self.store, style_ptr)
			.map_err(|e| format!("Failed to free style: {}", e))
	}
}

/// Write a string to WASM memory and return the pointer
fn write_string_to_memory(
	inst: &mut ReusableInstance,
	s: &str,
) -> Result<i32, String> {
	let bytes = s.as_bytes();
	let len = bytes.len() as i32;

	let ptr = inst
		.malloc
		.call(&mut inst.store, len)
		.map_err(|e| format!("Failed to allocate memory: {}", e))?;

	if ptr == 0 {
		return Err("malloc returned null".to_string());
	}

	// Write bytes to memory
	inst.memory
		.write(&mut inst.store, ptr as usize, bytes)
		.map_err(|e| format!("Failed to write to memory: {}", e))?;

	Ok(ptr)
}

/// Read a string from WASM memory
fn read_string_from_memory(
	store: &Store<StoreCtx>,
	memory: &Memory,
	ptr: i32,
	len: i32,
) -> Result<String, String> {
	if ptr == 0 || len == 0 {
		return Ok(String::new());
	}

	let mut buffer = vec![0u8; len as usize];
	memory
		.read(store, ptr as usize, &mut buffer)
		.map_err(|e| format!("Failed to read from memory: {}", e))?;

	String::from_utf8(buffer).map_err(|e| format!("Invalid UTF-8: {}", e))
}

/// Formatter implementation for C-family languages via clang-format WASM.
pub struct ClangFormatter;

/// Static formatter instance registered by `fama`.
pub static FORMATTER: ClangFormatter = ClangFormatter;

impl Formatter for ClangFormatter {
	fn name(&self) -> &'static str {
		"clang"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&[
			"c", "h", "cpp", "cc", "cxx", "hpp", "hxx", "hh", "m", "mm",
			"java", "proto", "cu", "cuh", "hlsl", "hlsli", "metal", "glsl",
			"vert", "frag", "comp", "geom", "tesc", "tese", "sv", "svh", "vh",
			"v",
		]
	}

	fn linguist_languages(&self, ext: &str) -> &'static [&'static str] {
		match ext {
			"v" => &["Verilog", "SystemVerilog"],
			"m" => &["Objective-C"],
			_ => &[],
		}
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		let ext = path.extension().and_then(|e| e.to_str());
		// LLVM clang-format maps .v/.sv/.svh to Verilog, while .vh may need an
		// explicit .svh hint so it doesn't fall back to C++.
		let assumed_path = if ext == Some("vh") {
			Cow::Owned(path.with_extension("svh"))
		} else {
			Cow::Borrowed(path)
		};
		format_file(content, assumed_path.to_str().unwrap_or(""))
	}

	fn precompile(&self, output_dir: &Path) -> Option<Result<PathBuf, String>> {
		let result = Engine::new(&fama_wasm::default_engine_config())
			.map_err(|e| format!("Failed to create wasmtime engine: {e}"))
			.and_then(|engine| {
				fama_wasm::precompile_to_dir(
					&engine,
					ARTIFACT_PREFIX,
					artifact_hash(),
					decompress_wasm,
					output_dir,
				)
			});
		Some(result)
	}
}

/// Resolve the assumed filename passed to `clang-format`.
///
/// For `.h` headers that clearly contain no Objective-C constructs, passing
/// `.hpp` avoids LLVM `guessLanguage()`'s redundant full-file
/// `ObjCHeaderStyleGuesser` parse pass while keeping identical C/C++ formatting.
fn effective_assumed_path<'a>(content: &str, path: &'a str) -> Cow<'a, str> {
	let p = Path::new(path);
	if p.extension().and_then(|e| e.to_str()) == Some("h")
		&& !chunker::might_be_objc_header(content)
	{
		let mut owned = path.to_string();
		owned.push_str("pp");
		Cow::Owned(owned)
	} else {
		Cow::Borrowed(path)
	}
}

/// Format a single unit of source code via the thread-local WASM instance.
fn format_single_wasm(content: &str, path: &str) -> Result<String, String> {
	with_reused_instance(|inst| {
		inst.store.data_mut().clear_stderr();

		// Write input strings to WASM memory
		let code_ptr = write_string_to_memory(inst, content)?;
		let code_len = content.len() as i32;

		let filename_ptr = write_string_to_memory(inst, path)?;
		let filename_len = path.len() as i32;

		// Call format
		let status =
			inst.wasm_format
				.call(
					&mut inst.store,
					(code_ptr, code_len, filename_ptr, filename_len),
				)
				.map_err(|e| match inst.store.data().stderr_summary() {
					Some(stderr) => {
						format!("Failed to call wasm_format: {e} (stderr: {stderr})")
					}
					None => format!("Failed to call wasm_format: {e}"),
				})?;

		// Free input memory
		inst.free
			.call(&mut inst.store, code_ptr)
			.map_err(|e| format!("Failed to free code: {}", e))?;
		inst.free
			.call(&mut inst.store, filename_ptr)
			.map_err(|e| format!("Failed to free filename: {}", e))?;

		match status {
			0 => {
				// Success - get the result
				read_result(inst)
			}
			1 => {
				// Error - get error message
				let error_msg = read_result(inst)?;
				Err(error_msg)
			}
			2 => {
				// Unchanged - return original content
				Ok(content.to_string())
			}
			_ => Err(format!("Unknown status code: {}", status)),
		}
	})
}

/// Format code using clang-format WASM
///
/// # Arguments
/// * `content` - The source code to format
/// * `path` - The file path (used to determine language)
///
/// # Returns
/// * `Ok(String)` - The formatted code
/// * `Err(String)` - Error message if formatting failed
pub fn format_file(content: &str, path: &str) -> Result<String, String> {
	let assumed = effective_assumed_path(content, path);
	let ext = Path::new(path).extension().and_then(|e| e.to_str());

	if chunker::is_c_preprocessor_extension(ext) {
		if let Some(chunks) = chunker::plan_chunks(content) {
			let line_ending = chunker::line_ending_str(content);
			let formatted_chunks: Result<Vec<String>, String> = chunks
				.par_iter()
				.map(|chunk| {
					if chunk.body.trim().is_empty() {
						Ok(chunk.body.to_string())
					} else {
						format_single_wasm(chunk.body, &assumed)
					}
				})
				.collect();
			let formatted_chunks = formatted_chunks?;

			let mut out = String::with_capacity(content.len() + 64);
			for (chunk, formatted) in chunks.iter().zip(formatted_chunks) {
				out.push_str(&formatted);
				if !chunk.is_last && !formatted.ends_with('\n') {
					out.push_str(line_ending);
				}
				if chunk.preserve_blank_line {
					out.push_str(line_ending);
				}
			}
			return Ok(out);
		}
	}

	format_single_wasm(content, &assumed)
}

/// Read the result (or error message) written by the last `wasm_format` call
/// and free it on the WASM side
fn read_result(inst: &mut ReusableInstance) -> Result<String, String> {
	let result_ptr = inst
		.get_result_ptr
		.call(&mut inst.store, ())
		.map_err(|e| format!("Failed to get result ptr: {}", e))?;
	let result_len = inst
		.get_result_len
		.call(&mut inst.store, ())
		.map_err(|e| format!("Failed to get result len: {}", e))?;

	let result = read_string_from_memory(
		&inst.store,
		&inst.memory,
		result_ptr,
		result_len,
	)?;

	inst.free_result
		.call(&mut inst.store, ())
		.map_err(|e| format!("Failed to free result: {}", e))?;

	Ok(result)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_format_simple_c() {
		let input = "int main(){return 0;}";
		let result = format_file(input, "test.c");
		assert!(result.is_ok(), "Format failed: {:?}", result);
		let formatted = result.unwrap();
		assert!(formatted.contains("int main()"), "Output: {}", formatted);
	}

	#[test]
	fn test_format_cpp() {
		let input = "class Foo{public:void bar(){}};";
		let result = format_file(input, "test.cpp");
		assert!(result.is_ok(), "Format failed: {:?}", result);
	}

	#[test]
	fn test_format_uses_tabs() {
		// Test that tabs are used for indentation (per CONFIG)
		let input = "int main() {\nint x = 1;\nreturn x;\n}";
		let result = format_file(input, "test.c");
		assert!(result.is_ok(), "Format failed: {:?}", result);
		let formatted = result.unwrap();
		// Check that output uses tabs for indentation
		assert!(
			formatted.contains("\tint x"),
			"Expected tab indentation, got: {}",
			formatted
		);
	}

	#[test]
	fn test_style_config_generation() {
		let style = generate_style_config();
		// Verify config matches fama settings
		assert!(style.contains("UseTab: Always"), "Style: {}", style);
		assert!(style.contains("IndentWidth: 4"), "Style: {}", style);
		assert!(style.contains("ColumnLimit: 80"), "Style: {}", style);
	}

	#[test]
	fn test_reused_instance_formats_repeatedly() {
		// The per-thread instance is reused across calls; every call must
		// still produce a correct, independent result.
		let creations_before = INSTANCE_CREATIONS.with(|count| count.get());
		for i in 0..25 {
			let input = format!("int main(){{int x={i};return x;}}");
			let formatted = format_file(&input, "test.c")
				.unwrap_or_else(|e| panic!("call {i} failed: {e}"));
			assert!(
				formatted.contains("int main()"),
				"call {i} lost main: {formatted}"
			);
			assert!(
				formatted.contains(&format!("x = {i};")),
				"call {i} wrong body: {formatted}"
			);
		}

		// 25 sequential calls on this thread must create exactly one instance
		let creations_after = INSTANCE_CREATIONS.with(|count| count.get());
		assert_eq!(
			creations_after - creations_before,
			1,
			"instance was not reused across sequential calls"
		);
	}

	#[test]
	fn test_reused_instance_parallel() {
		// Exercise the per-thread reuse across rayon worker threads
		use rayon::prelude::*;

		(0..32).into_par_iter().for_each(|i| {
			let input = format!("int main(){{int y={i};return y;}}");
			let formatted = format_file(&input, "test.c")
				.unwrap_or_else(|e| panic!("call {i} failed: {e}"));
			assert!(
				formatted.contains(&format!("y = {i};")),
				"call {i} wrong body: {formatted}"
			);
		});
	}

	#[test]
	fn test_format_cuda_hlsl_metal_glsl_verilog() {
		let cases = [
			(
				"kernel.cu",
				"__global__ void k(int*a){int i=threadIdx.x;a[i]=i;}",
				"threadIdx.x",
			),
			(
				"shader.hlsl",
				"float4 main(float4 pos:SV_POSITION):SV_TARGET{return pos;}",
				"SV_POSITION",
			),
			(
				"shader.metal",
				"kernel void add(device float*a[[buffer(0)]],uint i[[thread_position_in_grid]]){a[i]+=1;}",
				"buffer(0)",
			),
			(
				"shader.frag",
				"void main(){vec4 c=vec4(1.0);gl_FragColor=c;}",
				"gl_FragColor",
			),
			(
				"top.sv",
				"module top(input logic a,output logic b);assign b=a;endmodule",
				"endmodule",
			),
			(
				"defs.vh",
				"module defs(input wire a,output wire b);assign b=a;endmodule",
				"endmodule",
			),
		];
		for (name, input, expected) in cases {
			let once = ClangFormatter
				.format(input, Path::new(name))
				.unwrap_or_else(|e| panic!("{name} failed: {e}"));
			assert!(once.contains(expected), "{name}: {once}");
			let twice = ClangFormatter
				.format(&once, Path::new(name))
				.unwrap_or_else(|e| panic!("{name} idempotence failed: {e}"));
			assert_eq!(once, twice, "{name} not idempotent");
		}
	}

	#[test]
	fn test_linguist_languages_for_v_and_m() {
		assert!(ClangFormatter.needs_content_check("v"));
		assert!(ClangFormatter.needs_content_check("m"));
		assert!(!ClangFormatter.needs_content_check("cpp"));
		assert!(!ClangFormatter.needs_content_check("sv"));

		assert_eq!(
			ClangFormatter.linguist_languages("v"),
			&["Verilog", "SystemVerilog"]
		);
		assert_eq!(ClangFormatter.linguist_languages("m"), &["Objective-C"]);
		assert!(ClangFormatter.linguist_languages("cpp").is_empty());
	}

	#[test]
	fn test_large_heavy_cpp_header_no_trap_and_idempotent() {
		// Reproduces the exact `fmt/test/gtest/gtest/gtest.h` (464 KB) failure
		// mode: nested `#ifndef` include guards combined with a 22-branch
		// `#ifdef`/`#elif` platform ladder and nested `#if` conditionals
		// (pp_branch_product >= 2640) plus 450 KB+ of heavy template C++.
		// Without PP-aware chunking, LLVM's `UnwrappedLineParser::parse()`
		// multiplies branch counts across the file, exhausts WASM32's 2 GiB
		// linear memory, and traps with `wasm trap: unreachable`.
		let mut src = String::with_capacity(500 * 1024);
		src.push_str(
			"#ifndef AMALGAMATED_GTEST_H_\n\
			 #define AMALGAMATED_GTEST_H_\n\
			 #include <cstddef>\n\
			 #include <vector>\n\n\
			 #ifndef AMALGAMATED_INTERNAL_H_\n\
			 #define AMALGAMATED_INTERNAL_H_\n\n\
			 #ifndef AMALGAMATED_PORT_H_\n\
			 #define AMALGAMATED_PORT_H_\n\n\
			 #ifndef AMALGAMATED_PORT_ARCH_H_\n\
			 #define AMALGAMATED_PORT_ARCH_H_\n\
			 #ifdef __CYGWIN__\n\
			 # define OS_CYGWIN 1\n\
			 #elif defined(_WIN32)\n\
			 # define OS_WINDOWS 1\n\
			 # ifdef _WIN32_WCE\n\
			 #  define OS_WIN_MOBILE 1\n\
			 # elif defined(WINAPI_FAMILY)\n\
			 #  if WINAPI_PARTITION_A\n\
			 #   define OS_WIN_A 1\n\
			 #  elif WINAPI_PARTITION_B\n\
			 #   define OS_WIN_B 1\n\
			 #  elif WINAPI_PARTITION_C\n\
			 #   define OS_WIN_C 1\n\
			 #  elif WINAPI_PARTITION_D\n\
			 #   define OS_WIN_D 1\n\
			 #  else\n\
			 #   define OS_WIN_DEFAULT 1\n\
			 #  endif\n\
			 # else\n\
			 #  define OS_WIN_DESKTOP 1\n\
			 # endif\n",
		);
		for i in 0..20 {
			src.push_str(&format!(
				"#elif defined(__PLAT_{i}__)\n# define OS_PLAT_{i} 1\n"
			));
		}
		src.push_str(
			"#endif\n\
			 #endif\n\n\
			 #if FEAT_A\n\
			 # define MODE 1\n\
			 #elif FEAT_B\n\
			 # define MODE 2\n\
			 #elif FEAT_C\n\
			 # define MODE 3\n\
			 #else\n\
			 # define MODE 4\n\
			 #endif\n\n\
			 #if OUTER_ALT\n\
			 int alt_val = 1;\n\
			 #else\n\
			 int alt_val = 2;\n\
			 #endif\n\n",
		);

		// Add >450 KB of realistic template-heavy C++ (including digit
		// separators, raw strings, and a clang-format off block).
		src.push_str(
			"// clang-format off\n\
			 static const int kRawTable[] = {1,  2,   3,    4};\n\
			 // clang-format on\n\n",
		);
		for i in 0..1300 {
			src.push_str(&format!(
				"namespace testing_{i} {{\n\
				 template <typename T, typename U = std::vector<T>>\n\
				 class MatcherImpl_{i} {{\n\
				 public:\n\
				 explicit MatcherImpl_{i}(int limit=1'000'000):limit_(limit){{}}\n\
				 bool match(const T& x,const U& ys) const {{\n\
				 const char* raw = R\"delim({{unbalanced ( [)delim\";\n\
				 return (int)ys.size()<limit_&&raw!=nullptr&&x==x;\n\
				 }}\n\
				 private:\n\
				 int limit_;\n\
				 }};\n\
				 }} // namespace testing_{i}\n\n"
			));
		}
		src.push_str("#endif\n#endif\n#endif\n");

		assert!(
			src.len() > 400 * 1024,
			"reproducer must exceed 400 KB, got {} bytes",
			src.len()
		);
		assert!(
			chunker::pp_branch_product(&src) >= 1000,
			"expected extreme PP branch product, got {}",
			chunker::pp_branch_product(&src)
		);

		let once = ClangFormatter
			.format(&src, Path::new("gtest.h"))
			.expect("large heavy C++ header should format without trapping");
		assert!(
			once.contains("int limit = 1'000'000"),
			"expected C++ template body to be formatted"
		);
		assert!(
			once.contains("static const int kRawTable[] = {1,  2,   3,    4};"),
			"clang-format off block must be preserved verbatim"
		);

		let twice = ClangFormatter
			.format(&once, Path::new("gtest.h"))
			.expect("second pass should succeed");
		assert_eq!(
			once, twice,
			"formatting large C++ header must be idempotent"
		);
	}

	#[test]
	fn test_chunked_matches_single_shot_formatting() {
		let mut src = String::from(
			"#ifndef SAMPLE_H_\n\
			 #define SAMPLE_H_\n\n\
			 #include <vector>\n\
			 #include <algorithm>\n\n\
			 #if OPT_A\n\
			 #define VAL 1\n\
			 #elif OPT_B\n\
			 #define VAL 2\n\
			 #elif OPT_C\n\
			 #if SUB_1\n\
			 #define VAL 3\n\
			 #elif SUB_2\n\
			 #define VAL 4\n\
			 #else\n\
			 #define VAL 5\n\
			 #endif\n\
			 #elif OPT_D\n\
			 #define VAL 6\n\
			 #elif OPT_E\n\
			 #define VAL 7\n\
			 #else\n\
			 #define VAL 8\n\
			 #endif\n\n",
		);
		// Enough lines so prod (6 * 3 = 18) * lines >= 16_000 triggers chunking
		// while still being fast enough for single-shot comparison.
		for i in 0..160 {
			src.push_str(&format!(
				"template <typename T>\n\
				 int compute_{i}(const T* ptr,int n){{\n\
				 int sum=0;\n\
				 for(int k=0;k<n;++k){{sum+=k;}}\n\
				 return ptr?sum:0;\n\
				 }}\n\n"
			));
		}
		src.push_str("#endif // SAMPLE_H_\n");

		assert!(
			chunker::plan_chunks(&src).is_some(),
			"fixture should activate chunked formatting"
		);

		let chunked = format_file(&src, "sample.h")
			.expect("chunked formatting should succeed");
		let single_shot = format_single_wasm(&src, "sample.hpp")
			.expect("single-shot formatting should succeed");
		assert_eq!(
			chunked, single_shot,
			"chunked formatting must match single-shot clang-format byte-for-byte"
		);

		let twice = format_file(&chunked, "sample.h")
			.expect("second pass should succeed");
		assert_eq!(chunked, twice, "chunked formatting must be idempotent");
	}

	#[test]
	fn test_objc_header_preserves_objc_detection() {
		let objc_h = "@interface Greeter : NSObject\n- (void)sayHello:(NSString *)name;\n@end\n";
		assert_eq!(
			effective_assumed_path(objc_h, "Greeter.h").as_ref(),
			"Greeter.h"
		);
		let formatted = format_file(objc_h, "Greeter.h")
			.expect("ObjC header should format cleanly");
		assert!(formatted.contains("@interface Greeter"), "{formatted}");

		let cpp_h =
			"#ifndef FOO_H\n#define FOO_H\nint add(int a,int b);\n#endif\n";
		assert_eq!(effective_assumed_path(cpp_h, "foo.h").as_ref(), "foo.hpp");
	}
}

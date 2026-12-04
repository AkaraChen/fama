//! WASM fallback backend for Dart formatting via `dart2wasm` + `wasmtime`.
//!
//! Used on platforms not yet supported by `medz/dartc` (such as Windows and
//! non-glibc Linux / Intel macOS).
//!
//! Hosting dart2wasm without a JS engine takes three pieces (see `shims`):
//!
//! 1. ~4200 constant strings imported as immutable `(ref extern)` globals
//!    whose import name is the string content (the js-string builtins
//!    "imported string constants" mechanism). Defined here per instantiation.
//! 2. The `wasm:js-string` builtin functions, implemented over UTF-16
//!    strings since wasmtime has no JS engine to provide them.
//! 3. The `dart2wasm::*` js-interop runtime helpers, implemented over a small
//!    Rust "JS value" model. The compiled `main` registers a Dart closure as
//!    `globalThis.format`; calling it through its trampoline funcref runs
//!    dart_style and returns a `{success, code, error}` object.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use fama_common::{LineEnding, CONFIG};
use wasmtime::{
	AsContext, Engine, ExternRef, Global, Mutability, Rooted, Store, Tag, Val,
	ValType,
};

use crate::jsval::JsVal;
use crate::shims;

/// Zstd-compressed embedded dart_style WASM binary (dart2wasm output, ~256KB zst)
const DART_FMT_WASM_ZST: &[u8] = include_bytes!("../wasm/dart_fmt.wasm.zst");

const ARTIFACT_PREFIX: &str = "dart_fmt";

/// Compile-time sha256 prefix of `wasm/dart_fmt.wasm.zst`; binds precompiled
/// artifacts to the exact module with zero runtime decompression or hashing.
fn artifact_hash() -> &'static str {
	env!("DART_FMT_WASM_HASH")
}

fn decompress_wasm() -> Cow<'static, [u8]> {
	Cow::Owned(
		fama_wasm::decompress_zstd(DART_FMT_WASM_ZST)
			.expect("failed to decompress dart_fmt module"),
	)
}

fn engine_config() -> wasmtime::Config {
	let mut cfg = fama_wasm::default_engine_config();
	// dart2wasm output: wasm GC types plus standard `try_table` exceptions
	// (the legacy-exceptions output of older Dart SDKs is NOT compilable by
	// wasmtime; the vendored module was built with Dart >= 3.14)
	cfg.wasm_gc(true);
	cfg.wasm_exceptions(true);
	cfg
}

/// Store context: state lives in the per-thread host registry instead
pub(crate) struct StoreCtx;

struct CachedModule {
	engine: wasmtime::Engine,
	module: wasmtime::Module,
}

static CACHED_MODULE: OnceLock<CachedModule> = OnceLock::new();

fn get_cached_module() -> &'static CachedModule {
	CACHED_MODULE.get_or_init(|| {
		let engine = Engine::new(&engine_config())
			.expect("Failed to create wasmtime engine");

		// Prefer a precompiled artifact (shipped with releases or cached by
		// a previous run): deserializing takes milliseconds versus ~1.5s to
		// Cranelift-compile the ~900KB module
		let module = fama_wasm::load_or_compile(
			&engine,
			ARTIFACT_PREFIX,
			artifact_hash(),
			decompress_wasm,
		)
		.expect("Failed to compile WASM module");

		CachedModule { engine, module }
	})
}

/// Define the string-constant globals (import name == string content) and
/// the `WebAssembly.JSTag` the module imports
fn define_string_globals(
	store: &mut Store<StoreCtx>,
	linker: &mut wasmtime::Linker<StoreCtx>,
	module: &wasmtime::Module,
) -> Result<(), String> {
	for imp in module.imports() {
		match imp.ty() {
			wasmtime::ExternType::Global(gt) => {
				// Every global import is a js-string builtins string
				// constant: `(import "" "<content>" (global (ref extern)))`
				// (the empty name is the empty string constant). The
				// content is the non-nullable `(ref extern)`, a subtype of
				// `EXTERNREF`.
				if gt.mutability() != Mutability::Const
					|| !gt.content().matches(&ValType::EXTERNREF)
				{
					return Err(format!(
						"dart_fmt: unexpected global import {}::{}",
						imp.module(),
						imp.name()
					));
				}
				let value =
					ExternRef::new(&mut *store, JsVal::string(imp.name()))
						.map_err(|e| {
							format!("dart_fmt: allocating constant: {e}")
						})?;
				let global = Global::new(
					&mut *store,
					wasmtime::GlobalType::new(
						gt.content().clone(),
						Mutability::Const,
					),
					Val::ExternRef(Some(value)),
				)
				.map_err(|e| {
					format!("dart_fmt: creating constant global: {e}")
				})?;
				linker
					.define(&*store, imp.module(), imp.name(), global)
					.map_err(|e| {
						format!("dart_fmt: defining constant global: {e}")
					})?;
			}
			wasmtime::ExternType::Tag(tag_ty) => {
				// WebAssembly.JSTag, used to catch JS exceptions; this host
				// never throws through it, so Dart-level catches simply
				// never fire
				let tag = Tag::new(&mut *store, &tag_ty)
					.map_err(|e| format!("dart_fmt: creating JSTag: {e}"))?;
				linker
					.define(&*store, imp.module(), imp.name(), tag)
					.map_err(|e| format!("dart_fmt: defining JSTag: {e}"))?;
			}
			_ => {}
		}
	}
	Ok(())
}

/// A fully initialized WASM instance ready to format files.
///
/// `main` has already run: the Dart `format` closure is captured in the
/// per-thread host registry, ready to be invoked through its trampoline.
struct ReusableInstance {
	store: Store<StoreCtx>,
}

thread_local! {
	/// Per-thread instance pool (wasmtime's `Store` is `Send` but not
	/// `Sync`). Reusing an instance across files skips instantiation and the
	/// ~4200 constant-string globals for every file after the first one on
	/// each rayon worker.
	static INSTANCE: RefCell<Option<ReusableInstance>> =
		const { RefCell::new(None) };
}

thread_local! {
	// Counter of instance creations on this thread, for asserting reuse in
	// tests
	#[cfg(test)]
	pub(crate) static INSTANCE_CREATIONS: std::cell::Cell<usize> =
		const { std::cell::Cell::new(0) };
}

/// Run `f` with a reusable per-thread instance.
///
/// The instance is kept for future calls on success. On error it is dropped,
/// so the next call starts from a fresh instance instead of a poisoned one.
fn with_reused_instance<R>(
	f: impl FnOnce(&mut Store<StoreCtx>) -> Result<R, String>,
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

		let ReusableInstance { store } = reusable.as_mut().unwrap();

		match f(store) {
			Ok(result) => {
				*slot = reusable.take();
				Ok(result)
			}
			Err(error) => Err(error),
		}
	})
}

/// Create a store and instance, running the module's `main` so the Dart
/// `format` closure registers itself with the host
fn create_instance() -> Result<ReusableInstance, String> {
	let cached = get_cached_module();

	// Drop handles belonging to a previous instance's GC heap
	shims::reset_host_state();

	let mut store = Store::new(&cached.engine, StoreCtx);

	let mut linker = wasmtime::Linker::new(&cached.engine);
	shims::define(&mut linker, &cached.engine)?;
	define_string_globals(&mut store, &mut linker, &cached.module)?;

	let instance = linker
		.instantiate(&mut store, &cached.module)
		.map_err(|e| format!("Failed to instantiate dart_fmt module: {e:#}"))?;

	// Invoke main with an empty JS arguments array; this registers the
	// `format` closure via the dart2wasm `globalThis.format` helper
	let invoke_main: wasmtime::TypedFunc<(Rooted<ExternRef>,), ()> = instance
		.get_typed_func(&mut store, "$invokeMain")
		.map_err(|e| format!("Failed to get $invokeMain: {e}"))?;
	let args = ExternRef::new(&mut store, JsVal::Array(Vec::new()))
		.map_err(|e| format!("dart_fmt: allocating main args: {e}"))?;
	invoke_main
		.call(&mut store, (args,))
		.map_err(|e| format!("Failed to run dart_fmt main: {e}"))?;

	if shims::format_fn_id().is_none() {
		return Err("dart_fmt: module main did not register a format closure"
			.to_string());
	}

	Ok(ReusableInstance { store })
}

/// Options JSON consumed by dart_fmt's binding: `pageWidth` from fama's
/// line width, `lineEnding` from fama's line ending setting (dart_style
/// expects the literal line-ending characters)
pub(crate) fn build_options_json() -> String {
	let line_ending = match CONFIG.line_ending {
		LineEnding::Lf => "\\n",
		LineEnding::Crlf => "\\r\\n",
	};
	format!(
		"{{\"pageWidth\":{},\"lineEnding\":\"{}\"}}",
		CONFIG.line_width, line_ending
	)
}

/// Call the captured Dart `format` closure through its trampoline funcref
/// with (source, filename, optionsJson) and decode the FormatResult object
fn format_via_wasm(
	store: &mut Store<StoreCtx>,
	source: &str,
	filename: &str,
	options_json: &str,
) -> Result<String, String> {
	let format_fn = shims::format_fn_id()
		.ok_or_else(|| "dart_fmt: format closure not registered".to_string())?;
	let (trampoline, closure) =
		shims::registered_fn(format_fn).ok_or_else(|| {
			"dart_fmt: format closure lost from registry".to_string()
		})?;
	let closure = closure.ok_or_else(|| {
		"dart_fmt: format closure without Dart object".to_string()
	})?;

	// Sanity-check the trampoline signature: (closure, argc, arg0, arg1, arg2)
	let ty = trampoline.ty(&*store);
	let params: Vec<ValType> = ty.params().collect();
	let externref_ok = |p: &ValType| p.matches(&ValType::EXTERNREF);
	if params.len() != 5
		|| !externref_ok(&params[0])
		|| !ValType::eq(&params[1], &ValType::I32)
		|| !externref_ok(&params[2])
		|| !externref_ok(&params[3])
		|| !externref_ok(&params[4])
	{
		return Err(format!(
			"dart_fmt: unexpected format trampoline signature ({params:?})"
		));
	}

	let mut args = vec![
		Val::ExternRef(Some(closure.to_rooted(&mut *store))),
		Val::I32(3),
	];
	for value in [source, filename, options_json] {
		let externref = ExternRef::new(&mut *store, JsVal::string(value))
			.map_err(|e| format!("dart_fmt: allocating argument: {e}"))?;
		args.push(Val::ExternRef(Some(externref)));
	}

	let mut results = [Val::ExternRef(None)];
	trampoline
		.call(&mut *store, &args, &mut results)
		.map_err(|e| format!("dart_fmt: format call failed: {e:#?}"))?;

	let Val::ExternRef(Some(result)) = &results[0] else {
		return Err("dart_fmt: format returned null".to_string());
	};
	let payload = result
		.data::<StoreCtx>(store.as_context())
		.map_err(|e| format!("dart_fmt: reading result: {e}"))?
		.ok_or_else(|| "dart_fmt: result is not an externref".to_string())?;
	let payload = payload
		.downcast_ref::<JsVal>()
		.ok_or_else(|| "dart_fmt: result payload mismatch".to_string())?;

	let JsVal::Object(fields) = payload else {
		return Err(format!("dart_fmt: unexpected result {payload:?}"));
	};

	// dart2wasm may pass small values (including the success flag) as i31
	// references, which read back as JS numbers
	let is_truthy = |v: &JsVal| match v {
		JsVal::Bool(b) => *b,
		JsVal::Number(n) => *n != 0.0,
		_ => false,
	};

	if is_truthy(&fields.get("success")) {
		match fields.get("code") {
			JsVal::String(code) => Ok(code.to_rust()),
			other => Err(format!("dart_fmt: success without code: {other:?}")),
		}
	} else {
		match fields.get("error") {
			JsVal::String(error) => Err(error.to_rust()),
			_ => Err("dart_fmt: formatting failed".to_string()),
		}
	}
}

pub(crate) fn format_file(content: &str, path: &str) -> Result<String, String> {
	with_reused_instance(|store| {
		format_via_wasm(store, content, path, &build_options_json())
	})
}

pub(crate) fn precompile(output_dir: &Path) -> Result<PathBuf, String> {
	Engine::new(&engine_config())
		.map_err(|e| format!("Failed to create wasmtime engine: {e}"))
		.and_then(|engine| {
			fama_wasm::precompile_to_dir(
				&engine,
				ARTIFACT_PREFIX,
				artifact_hash(),
				decompress_wasm,
				output_dir,
			)
		})
}

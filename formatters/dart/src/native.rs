//! Native Dart formatter backend powered by `medz/dartc` AOT static library.
//!
//! Links `libdartfmt.a` (decompressed from `native/libdartfmt-<target>.a.zst`
//! in `build.rs`) and exposes both single-file (`fama_dart_format`) and
//! multi-core batched (`fama_dart_format_batch`) formatting via C FFI.

use std::ptr;
use std::slice;

use fama_common::{LineEnding, CONFIG};

/// Slot status codes written by `fama_dart_format_batch`.
const STATUS_FORMATTED: u8 = 0;
const STATUS_ERROR: u8 = 1;
const STATUS_UNCHANGED: u8 = 2;
const STATUS_UNPOPULATED: u8 = 255;

extern "C" {
	fn fama_dart_format(
		src_ptr: *const u8,
		src_len: i64,
		page_width: i64,
		use_crlf: i64,
		out_ptr: *mut *mut u8,
		out_len: *mut i64,
	) -> i64;

	fn fama_dart_format_batch(
		src_ptrs: *const *const u8,
		src_lens: *const i64,
		count: i64,
		page_width: i64,
		use_crlf: i64,
		out_ptrs: *mut *mut u8,
		out_lens: *mut i64,
		out_statuses: *mut u8,
	) -> i64;
}

/// Take ownership of a `malloc`-allocated UTF-8 byte buffer from Dart, convert
/// it into a Rust `String`, and always free the underlying C buffer.
unsafe fn take_malloc_utf8(ptr: *mut u8, len: i64) -> Result<String, String> {
	if ptr.is_null() {
		if len == 0 {
			return Ok(String::new());
		}
		return Err(format!(
			"dart_fmt: native formatter returned null buffer with length {len}"
		));
	}

	let res = if len < 0 {
		Err(format!(
			"dart_fmt: native formatter returned negative length {len}"
		))
	} else {
		let bytes = unsafe { slice::from_raw_parts(ptr, len as usize) };
		std::str::from_utf8(bytes)
			.map(str::to_owned)
			.map_err(|e| format!("dart_fmt: invalid UTF-8 output: {e}"))
	};

	unsafe { libc::free(ptr.cast::<libc::c_void>()) };
	res
}

pub(crate) fn format_with_options(
	content: &str,
	page_width: u16,
	line_ending: LineEnding,
) -> Result<String, String> {
	let use_crlf = i64::from(matches!(line_ending, LineEnding::Crlf));
	let mut out_ptr: *mut u8 = ptr::null_mut();
	let mut out_len: i64 = 0;

	let rc = unsafe {
		fama_dart_format(
			content.as_ptr(),
			content.len() as i64,
			i64::from(page_width),
			use_crlf,
			&mut out_ptr,
			&mut out_len,
		)
	};

	let text = unsafe { take_malloc_utf8(out_ptr, out_len) };
	if rc == 0 {
		text
	} else {
		match text {
			Ok(msg) if !msg.is_empty() => Err(msg),
			Ok(_) => Err("dart_fmt: formatting failed".to_string()),
			Err(decode_err) => Err(decode_err),
		}
	}
}

pub(crate) fn format_file(content: &str, _path: &str) -> Result<String, String> {
	format_with_options(content, CONFIG.line_width, CONFIG.line_ending)
}

pub(crate) fn format_batch_with_options(
	contents: &[&str],
	page_width: u16,
	line_ending: LineEnding,
) -> Vec<Result<String, String>> {
	let count = contents.len();
	if count == 0 {
		return Vec::new();
	}
	if count == 1 {
		return vec![format_with_options(contents[0], page_width, line_ending)];
	}

	let src_ptrs: Vec<*const u8> =
		contents.iter().map(|s| s.as_ptr()).collect();
	let src_lens: Vec<i64> =
		contents.iter().map(|s| s.len() as i64).collect();
	let mut out_ptrs: Vec<*mut u8> = vec![ptr::null_mut(); count];
	let mut out_lens: Vec<i64> = vec![0; count];
	let mut out_statuses: Vec<u8> = vec![STATUS_UNPOPULATED; count];

	let use_crlf = i64::from(matches!(line_ending, LineEnding::Crlf));
	let _rc = unsafe {
		fama_dart_format_batch(
			src_ptrs.as_ptr(),
			src_lens.as_ptr(),
			count as i64,
			i64::from(page_width),
			use_crlf,
			out_ptrs.as_mut_ptr(),
			out_lens.as_mut_ptr(),
			out_statuses.as_mut_ptr(),
		)
	};

	let mut results = Vec::with_capacity(count);
	for i in 0..count {
		match out_statuses[i] {
			STATUS_FORMATTED => {
				results.push(unsafe {
					take_malloc_utf8(out_ptrs[i], out_lens[i])
				});
			}
			STATUS_UNCHANGED => {
				if !out_ptrs[i].is_null() {
					unsafe { libc::free(out_ptrs[i].cast::<libc::c_void>()) };
				}
				results.push(Ok(contents[i].to_owned()));
			}
			STATUS_ERROR => {
				let msg = match unsafe {
					take_malloc_utf8(out_ptrs[i], out_lens[i])
				} {
					Ok(s) if !s.is_empty() => s,
					Ok(_) => "dart_fmt: formatting failed".to_string(),
					Err(e) => e,
				};
				results.push(Err(msg));
			}
			other => {
				if !out_ptrs[i].is_null() {
					unsafe { libc::free(out_ptrs[i].cast::<libc::c_void>()) };
				}
				results.push(Err(format!(
					"dart_fmt: batch worker returned unexpected status {other} for slot {i}"
				)));
			}
		}
	}

	results
}

pub(crate) fn format_batch(contents: &[&str]) -> Vec<Result<String, String>> {
	format_batch_with_options(contents, CONFIG.line_width, CONFIG.line_ending)
}

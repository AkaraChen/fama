//! Preprocessor-aware safe chunking and header language detection for
//! `clang-format`.
//!
//! ## Why this exists
//!
//! Upstream LLVM `clang-format`'s `UnwrappedLineParser::parse()` tracks a
//! file-global `PPLevelBranchCount[depth]` across every `#if`/`#elif`/`#else`
//! nesting level and re-parses the **entire file** for the Cartesian product
//! `∏ PPLevelBranchCount[d]`, retaining all `AnnotatedLine` copies in heap
//! memory simultaneously.
//!
//! On amalgamated or heavily `#ifdef`-guarded C/C++ headers such as
//! `fmt/test/gtest/gtest/gtest.h` (464 KB, 12,399 lines, 7 nesting levels with
//! up to 22 `#elif` branches → 2,640 full-file parse passes), this blows past
//! WASM32's 2 GiB linear memory limit (`LLVM ERROR: out of memory` → `abort()`
//! → `wasm trap: unreachable`) and even hangs native `clang-format` for
//! minutes with multi-GB RSS. Smaller heavy headers like `fmt/format.h` (36
//! passes) and `gmock-gtest-all.cc` (96 passes) suffer 6–7x tail latency from
//! the same Cartesian-product re-parsing.
//!
//! Partitioning such files at lexically safe top-level boundaries (outside
//! braces/parens/brackets, strings, comments, macro continuations,
//! `clang-format off` regions, and multi-branch `#if` blocks) breaks the
//! spurious cross-file Cartesian product while preserving identical formatting
//! under fama's LLVM-based style (`IndentPPDirectives: None`,
//! `NamespaceIndentation: None`, `MaxEmptyLinesToKeep: 1`).

/// Minimum `pp_branch_product * line_count` cost before activating chunking.
/// Normal C/C++ files fall far below this and take the single-shot fast path.
const CHUNK_COST_THRESHOLD: u64 = 16_000;

/// Minimum branch product to consider chunking (avoids splitting files with
/// only simple `#if`/`#else` pairs).
const CHUNK_MIN_PROD: u64 = 8;

/// Target line count per chunk when partitioning a high-cost file.
const TARGET_CHUNK_LINES: usize = 400;

/// Maximum per-chunk branch product before preferring an earlier safe split
/// point to isolate multi-branch `#if`/`#elif` ladders.
const MAX_CHUNK_PP_PROD: u64 = 8;

/// Per-chunk `prod * lines` cost above which we also allow splits directly
/// inside `namespace { ... }` blocks (safe under LLVM's
/// `NamespaceIndentation: None`) to prevent OOM on giant single-namespace
/// amalgamated headers.
const OOM_RISK_COST: u64 = 250_000;

/// A formatting slice produced by [`plan_chunks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk<'a> {
	/// Source slice to pass to `clang-format` (inter-chunk trailing blank lines
	/// stripped so `clang-format` does not swallow paragraph separators).
	pub body: &'a str,
	/// Whether to emit one empty line after this chunk (matches LLVM's default
	/// `MaxEmptyLinesToKeep: 1`).
	pub preserve_blank_line: bool,
	/// True for the final chunk of the file.
	pub is_last: bool,
}

/// Whether `ext` uses the C/C++ preprocessor (`#if`/`#elif`/`#else`/`#endif`).
pub fn is_c_preprocessor_extension(ext: Option<&str>) -> bool {
	matches!(
		ext,
		Some(
			"c" | "h"
				| "cpp"
				| "cc"
				| "cxx"
				| "hpp"
				| "hxx"
				| "hh"
				| "m"
				| "mm"
				| "cu"
				| "cuh"
				| "hlsl"
				| "hlsli"
				| "metal"
				| "glsl"
				| "vert"
				| "frag"
				| "comp"
				| "geom"
				| "tesc"
				| "tese"
		)
	)
}

/// Conservatively check whether a `.h` file might be classified as Objective-C
/// (or carry an explicit `// clang-format Language:` override) by LLVM's
/// `guessLanguage` / `ObjCHeaderStyleGuesser`.
///
/// When this returns `false`, passing `.hpp` as the assumed filename to
/// `clang-format` skips `ObjCHeaderStyleGuesser`'s redundant full-file
/// `UnwrappedLineParser` pass with identical C/C++ formatting output.
pub fn might_be_objc_header(content: &str) -> bool {
	let bytes = content.as_bytes();
	if bytes.contains(&b'@')
		|| content.contains("#import")
		|| content.contains("clang-format Language:")
		|| content.contains("(^")
		|| content.contains("^(")
		|| content.contains("^{")
		|| content.contains("FOUNDATION_EXPORT")
		|| content.contains("FOUNDATION_EXTERN")
		|| content.contains("UIImage")
		|| content.contains("UIView")
	{
		return true;
	}

	// Check for Objective-C method declarations (`+ (` or `- (` at line start)
	// and Foundation identifiers (`NS*`, `CG*`) at identifier boundaries.
	for line in content.lines() {
		let trimmed = line.trim_start();
		if let Some(rest) = trimmed
			.strip_prefix('+')
			.or_else(|| trimmed.strip_prefix('-'))
		{
			if rest.trim_start().starts_with('(') {
				return true;
			}
		}
	}

	// Scan identifier tokens for `NS<Upper|_>` or `CG<Upper><Lower>` (matching
	// LLVM's `FoundationIdentifiers` and `NS_ENUM`/`NS_OPTIONS` keywords).
	let mut i = 0;
	while i < bytes.len() {
		let b = bytes[i];
		if b.is_ascii_alphabetic() || b == b'_' {
			let start = i;
			i += 1;
			while i < bytes.len()
				&& (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
			{
				i += 1;
			}
			let tok = &bytes[start..i];
			if tok.len() >= 3 {
				if tok[0] == b'N'
					&& tok[1] == b'S'
					&& (tok[2] == b'_'
						|| (tok[2].is_ascii_uppercase()
							&& tok
								.get(3)
								.is_some_and(|c| c.is_ascii_lowercase())))
				{
					return true;
				}
				if tok[0] == b'C'
					&& tok[1] == b'G'
					&& tok[2].is_ascii_uppercase()
					&& tok.get(3).is_some_and(|c| c.is_ascii_lowercase())
				{
					return true;
				}
			}
		} else {
			i += 1;
		}
	}

	false
}

/// Preprocessor conditional keyword kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PpKeyword {
	If,
	Ifdef,
	Ifndef,
	Elif,
	Else,
	Endif,
	Include,
}

/// Parse the leading preprocessor keyword on a line (ignoring leading spaces).
fn parse_pp_keyword(line: &str) -> Option<PpKeyword> {
	let rest = line.trim_start().strip_prefix('#')?.trim_start();
	let end = rest
		.bytes()
		.take_while(|b| b.is_ascii_alphabetic() || *b == b'_')
		.count();
	match &rest[..end] {
		"if" => Some(PpKeyword::If),
		"ifdef" => Some(PpKeyword::Ifdef),
		"ifndef" => Some(PpKeyword::Ifndef),
		"elif" | "elifdef" | "elifndef" => Some(PpKeyword::Elif),
		"else" => Some(PpKeyword::Else),
		"endif" => Some(PpKeyword::Endif),
		"include" | "import" => Some(PpKeyword::Include),
		_ => None,
	}
}

/// Compute LLVM `UnwrappedLineParser`'s Cartesian-product preprocessor branch
/// count (`∏ PPLevelBranchCount[d]`) for `content`.
pub fn pp_branch_product(content: &str) -> u64 {
	let mut max_per_level: Vec<u64> = Vec::new();
	let mut chain: Vec<u64> = Vec::new();

	for line in content.lines() {
		let Some(kw) = parse_pp_keyword(line) else {
			continue;
		};
		match kw {
			PpKeyword::If | PpKeyword::Ifdef | PpKeyword::Ifndef => {
				let level = chain.len();
				if level == max_per_level.len() {
					max_per_level.push(1);
				}
				chain.push(0);
			}
			PpKeyword::Elif | PpKeyword::Else => {
				let level = chain.len().saturating_sub(1);
				if let Some(top) = chain.last_mut() {
					*top += 1;
					let count = *top + 1;
					if count > max_per_level[level] {
						max_per_level[level] = count;
					}
				}
			}
			PpKeyword::Endif => {
				if let Some(top) = chain.pop() {
					let level = chain.len();
					let count = top + 1;
					if count > max_per_level[level] {
						max_per_level[level] = count;
					}
				}
			}
			PpKeyword::Include => {}
		}
	}

	max_per_level
		.into_iter()
		.fold(1u64, |acc, c| acc.saturating_mul(c))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BraceKind {
	Namespace,
	Other,
}

/// Byte span of a single line (including its trailing newline, if any).
#[derive(Debug, Clone, Copy)]
struct LineSpan {
	start: usize,
	end: usize,
}

fn split_line_spans(content: &str) -> Vec<LineSpan> {
	let mut spans = Vec::new();
	let bytes = content.as_bytes();
	let mut start = 0;
	for (i, &b) in bytes.iter().enumerate() {
		if b == b'\n' {
			spans.push(LineSpan { start, end: i + 1 });
			start = i + 1;
		}
	}
	if start < bytes.len() {
		spans.push(LineSpan {
			start,
			end: bytes.len(),
		});
	}
	spans
}

fn strip_line_ending(line: &str) -> &str {
	line.strip_suffix('\n')
		.map(|s| s.strip_suffix('\r').unwrap_or(s))
		.unwrap_or(line)
}

/// Match LLVM's `isClangFormatOnOff` comment convention.
fn update_clang_format_off(comment: &str, clang_format_off: &mut bool) {
	if comment == "/* clang-format off */" {
		*clang_format_off = true;
		return;
	}
	if comment == "/* clang-format on */" {
		*clang_format_off = false;
		return;
	}
	if let Some(rest) = comment.strip_prefix("// clang-format off") {
		if rest.is_empty() || rest.starts_with(':') {
			*clang_format_off = true;
		}
		return;
	}
	if let Some(rest) = comment.strip_prefix("// clang-format on") {
		if rest.is_empty() || rest.starts_with(':') {
			*clang_format_off = false;
		}
	}
}

/// Check if a non-blank, non-comment code line ends in a way that could be
/// continued by the next line (e.g. `template <typename T>` or binary op).
fn prev_code_line_looks_incomplete(line: &str) -> bool {
	let trimmed = line.trim();
	if trimmed.is_empty() || trimmed.starts_with('#') {
		return false;
	}
	// Strip a trailing // comment (best-effort; ignores // inside strings).
	let code = match trimmed.find("//") {
		Some(pos) => trimmed[..pos].trim_end(),
		None => trimmed,
	};
	if code.is_empty() {
		return false;
	}
	if matches!(
		code.as_bytes().last().copied(),
		Some(
			b'>' | b','
				| b':'
				| b'='
				| b'('
				| b'['
				| b'+'
				| b'-'
				| b'*'
				| b'&'
				| b'|'
				| b'?'
				| b'\\'
				| b'.'
		)
	) {
		return true;
	}
	// Bare keyword introducing a following block/declaration.
	let last_word = code
		.rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
		.next()
		.unwrap_or("");
	matches!(
		last_word,
		"else"
			| "do"
			| "try"
			| "namespace"
			| "class"
			| "struct"
			| "enum"
			| "template"
	)
}

/// Collect safe line indices (0 < idx < lines.len()) where `content` can be
/// partitioned without changing `clang-format` output.
fn find_safe_split_points(
	content: &str,
	lines: &[LineSpan],
	allow_namespace_braces: bool,
) -> Vec<usize> {
	// Pass 1: determine which `#if`/`#ifdef`/`#ifndef` blocks have `#elif` or
	// `#else` branches (or are unclosed).
	let mut pp_has_alt = vec![true; lines.len()];
	let mut pp_open_indices: Vec<(usize, bool)> = Vec::new();
	for (idx, span) in lines.iter().enumerate() {
		let line = &content[span.start..span.end];
		let Some(kw) = parse_pp_keyword(line) else {
			continue;
		};
		match kw {
			PpKeyword::If | PpKeyword::Ifdef | PpKeyword::Ifndef => {
				pp_open_indices.push((idx, false));
			}
			PpKeyword::Elif | PpKeyword::Else => {
				if let Some(top) = pp_open_indices.last_mut() {
					top.1 = true;
				}
			}
			PpKeyword::Endif => {
				if let Some((start_idx, has_alt)) = pp_open_indices.pop() {
					pp_has_alt[start_idx] = has_alt;
				}
			}
			PpKeyword::Include => {}
		}
	}

	// Pass 2: lexical scan tracking comments, strings, raw strings,
	// preprocessor continuations, `clang-format off`, brace/paren/bracket
	// depths, and open preprocessor blocks.
	struct OpenPp {
		is_ifndef: bool,
		has_alt: bool,
		saved_braces: Vec<BraceKind>,
		saved_paren: usize,
		saved_bracket: usize,
	}

	let mut in_block_comment = false;
	let mut raw_string_delim: Option<String> = None;
	let mut in_pp_cont = false;
	let mut clang_format_off = false;
	let mut brace_stack: Vec<BraceKind> = Vec::new();
	let mut paren: usize = 0;
	let mut bracket: usize = 0;
	let mut open_pp: Vec<OpenPp> = Vec::new();
	let mut pending_namespace = false;
	let mut last_non_blank_code = "";
	let mut safe_splits = Vec::new();

	for (idx, span) in lines.iter().enumerate() {
		let raw_line = &content[span.start..span.end];
		let s = strip_line_ending(raw_line);
		let cur_trimmed = s.trim();

		// Evaluate whether splitting immediately BEFORE line `idx` is safe.
		if idx > 0
			&& !in_block_comment
			&& raw_string_delim.is_none()
			&& !in_pp_cont
			&& !clang_format_off
			&& paren == 0
			&& bracket == 0
		{
			let braces_ok = if allow_namespace_braces {
				brace_stack.iter().all(|k| *k == BraceKind::Namespace)
			} else {
				brace_stack.is_empty()
			};
			let pp_ok = open_pp.iter().all(|p| p.is_ifndef && !p.has_alt);
			if braces_ok && pp_ok {
				let prev_s = strip_line_ending(
					&content[lines[idx - 1].start..lines[idx - 1].end],
				);
				let prev_trimmed = prev_s.trim();
				let is_blank_boundary =
					prev_trimmed.is_empty() && !cur_trimmed.is_empty();
				let prev_kw = parse_pp_keyword(prev_s);
				let cur_kw = parse_pp_keyword(s);
				let is_pp_boundary = (prev_kw == Some(PpKeyword::Endif)
					|| matches!(
						cur_kw,
						Some(
							PpKeyword::If
								| PpKeyword::Ifdef
								| PpKeyword::Ifndef
						)
					))
					&& prev_kw != Some(PpKeyword::Include)
					&& cur_kw != Some(PpKeyword::Include)
					&& !prev_trimmed.is_empty()
					&& !cur_trimmed.is_empty();

				if (is_blank_boundary
					&& !prev_code_line_looks_incomplete(last_non_blank_code))
					|| (is_pp_boundary
						&& !prev_code_line_looks_incomplete(
							last_non_blank_code,
						)) {
					safe_splits.push(idx);
				}
			}
		}

		// Determine if this line is part of a preprocessor directive.
		let mut is_pp = false;
		if !in_block_comment && raw_string_delim.is_none() {
			if in_pp_cont {
				is_pp = true;
			} else if cur_trimmed.starts_with('#') {
				is_pp = true;
				if let Some(kw) = parse_pp_keyword(s) {
					match kw {
						PpKeyword::If
						| PpKeyword::Ifdef
						| PpKeyword::Ifndef => {
							open_pp.push(OpenPp {
								is_ifndef: kw == PpKeyword::Ifndef,
								has_alt: pp_has_alt[idx],
								saved_braces: brace_stack.clone(),
								saved_paren: paren,
								saved_bracket: bracket,
							});
						}
						PpKeyword::Elif | PpKeyword::Else => {
							if let Some(top) = open_pp.last() {
								brace_stack.clone_from(&top.saved_braces);
								paren = top.saved_paren;
								bracket = top.saved_bracket;
							}
						}
						PpKeyword::Endif => {
							open_pp.pop();
						}
						PpKeyword::Include => {}
					}
				}
			}
		}

		// Scan lexical tokens on line `s`.
		let bytes = s.as_bytes();
		let n = bytes.len();
		let mut i = 0;
		let mut line_has_code = false;
		while i < n {
			if in_block_comment {
				if let Some(rel) = s[i..].find("*/") {
					in_block_comment = false;
					i += rel + 2;
				} else {
					i = n;
				}
				continue;
			}
			if let Some(delim) = raw_string_delim.as_deref() {
				let needle = format!("){delim}\"");
				if let Some(rel) = s[i..].find(&needle) {
					i += rel + needle.len();
					raw_string_delim = None;
				} else {
					i = n;
				}
				continue;
			}

			let b = bytes[i];
			// Line comment
			if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
				update_clang_format_off(
					s[i..].trim_end(),
					&mut clang_format_off,
				);
				break;
			}
			// Block comment
			if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
				if let Some(rel) = s[i + 2..].find("*/") {
					let end = i + 2 + rel + 2;
					update_clang_format_off(&s[i..end], &mut clang_format_off);
					i = end;
				} else {
					in_block_comment = true;
					i = n;
				}
				continue;
			}

			if !is_pp {
				if !b.is_ascii_whitespace() {
					line_has_code = true;
				}
				// Raw string literal: R"delim(...)delim"
				if b == b'R'
					&& i + 1 < n
					&& bytes[i + 1] == b'"'
					&& (i == 0
						|| !(bytes[i - 1].is_ascii_alphanumeric()
							|| bytes[i - 1] == b'_'))
				{
					let mut j = i + 2;
					while j < n
						&& bytes[j] != b'('
						&& !matches!(bytes[j], b' ' | b'\t' | b'\\' | b')')
					{
						j += 1;
					}
					if j < n && bytes[j] == b'(' {
						raw_string_delim = Some(s[i + 2..j].to_string());
						i = j + 1;
						continue;
					}
				}
				// Double-quoted string literal
				if b == b'"' {
					i += 1;
					while i < n {
						if bytes[i] == b'\\' {
							i += 2;
						} else if bytes[i] == b'"' {
							i += 1;
							break;
						} else {
							i += 1;
						}
					}
					continue;
				}
				// Char literal (ignoring C++14 digit separators like `1'000`)
				if b == b'\'' {
					if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
						i += 1;
						continue;
					}
					i += 1;
					while i < n {
						if bytes[i] == b'\\' {
							i += 2;
						} else if bytes[i] == b'\'' {
							i += 1;
							break;
						} else {
							i += 1;
						}
					}
					continue;
				}
				// Track `namespace` keyword to classify its `{`
				if b.is_ascii_alphabetic() || b == b'_' {
					let start = i;
					i += 1;
					while i < n
						&& (bytes[i].is_ascii_alphanumeric()
							|| bytes[i] == b'_')
					{
						i += 1;
					}
					if &s[start..i] == "namespace" {
						pending_namespace = true;
					}
					continue;
				}
				match b {
					b'{' => {
						let kind = if pending_namespace {
							pending_namespace = false;
							BraceKind::Namespace
						} else {
							BraceKind::Other
						};
						brace_stack.push(kind);
					}
					b'}' => {
						pending_namespace = false;
						brace_stack.pop();
					}
					b';' => {
						// `using namespace foo;` or `namespace a = b;`
						pending_namespace = false;
					}
					b'(' => paren += 1,
					b')' => paren = paren.saturating_sub(1),
					b'[' => bracket += 1,
					b']' => bracket = bracket.saturating_sub(1),
					_ => {}
				}
			}
			i += 1;
		}

		in_pp_cont = is_pp
			&& s.ends_with('\\')
			&& !in_block_comment
			&& raw_string_delim.is_none();
		if !cur_trimmed.is_empty() && (is_pp || line_has_code) {
			last_non_blank_code = s;
		}
	}

	safe_splits
}

/// Partition `lines` into `(start_line, end_line)` chunks using `safe_splits`.
fn partition_by_splits(
	content: &str,
	lines: &[LineSpan],
	safe_splits: &[usize],
) -> Vec<(usize, usize)> {
	let mut chunks = Vec::new();
	let mut cur_start = 0;
	let mut cur_end = 0;

	for &next_idx in safe_splits.iter().chain(std::iter::once(&lines.len())) {
		if next_idx <= cur_start {
			continue;
		}
		let cand = &content[lines[cur_start].start..lines[next_idx - 1].end];
		let cand_prod = pp_branch_product(cand);
		if cur_end > cur_start
			&& (next_idx - cur_start > TARGET_CHUNK_LINES
				|| cand_prod > MAX_CHUNK_PP_PROD)
		{
			chunks.push((cur_start, cur_end));
			cur_start = cur_end;
		}
		cur_end = next_idx;
	}
	if cur_start < lines.len() {
		chunks.push((cur_start, lines.len()));
	}
	chunks
}

/// Plan safe top-level chunks for `content` if its preprocessor branch cost
/// risks OOM or severe tail latency in `clang-format`'s `UnwrappedLineParser`.
///
/// Returns `None` when the file should be formatted as a single unit.
pub fn plan_chunks(content: &str) -> Option<Vec<Chunk<'_>>> {
	let prod = pp_branch_product(content);
	if prod < CHUNK_MIN_PROD {
		return None;
	}
	let line_count =
		content.as_bytes().iter().filter(|&&b| b == b'\n').count() as u64 + 1;
	if prod.saturating_mul(line_count) < CHUNK_COST_THRESHOLD && prod < 32 {
		return None;
	}

	let lines = split_line_spans(content);
	if lines.len() < 2 {
		return None;
	}

	let safe_splits = find_safe_split_points(content, &lines, false);
	let mut ranges = partition_by_splits(content, &lines, &safe_splits);

	// Fallback for giant single-namespace headers: if any chunk STILL exceeds
	// `OOM_RISK_COST`, refine it using `NamespaceIndentation: None` boundaries.
	let needs_ns_refinement = ranges.iter().any(|&(a, b)| {
		let slice = &content[lines[a].start..lines[b - 1].end];
		pp_branch_product(slice).saturating_mul((b - a) as u64) >= OOM_RISK_COST
	});
	if needs_ns_refinement {
		let ns_splits = find_safe_split_points(content, &lines, true);
		let mut refined = Vec::with_capacity(ranges.len());
		for (a, b) in ranges {
			let slice = &content[lines[a].start..lines[b - 1].end];
			if pp_branch_product(slice).saturating_mul((b - a) as u64)
				>= OOM_RISK_COST
			{
				let local_splits: Vec<usize> = ns_splits
					.iter()
					.copied()
					.filter(|&sp| sp > a && sp < b)
					.collect();
				if local_splits.is_empty() {
					refined.push((a, b));
				} else {
					let mut cur_start = a;
					let mut cur_end = a;
					for &next_idx in
						local_splits.iter().chain(std::iter::once(&b))
					{
						let cand = &content
							[lines[cur_start].start..lines[next_idx - 1].end];
						if cur_end > cur_start
							&& (next_idx - cur_start > TARGET_CHUNK_LINES
								|| pp_branch_product(cand) > MAX_CHUNK_PP_PROD)
						{
							refined.push((cur_start, cur_end));
							cur_start = cur_end;
						}
						cur_end = next_idx;
					}
					if cur_start < b {
						refined.push((cur_start, b));
					}
				}
			} else {
				refined.push((a, b));
			}
		}
		ranges = refined;
	}

	if ranges.len() < 2 {
		return None;
	}

	let total = ranges.len();
	let mut chunks = Vec::with_capacity(total);
	for (ci, (a, b)) in ranges.into_iter().enumerate() {
		let is_last = ci + 1 == total;
		let mut end = b;
		let mut trailing_blanks = 0usize;
		if !is_last {
			while end > a
				&& strip_line_ending(
					&content[lines[end - 1].start..lines[end - 1].end],
				)
				.trim()
				.is_empty()
			{
				end -= 1;
				trailing_blanks += 1;
			}
		}
		let body = if end > a {
			&content[lines[a].start..lines[end - 1].end]
		} else {
			""
		};
		chunks.push(Chunk {
			body,
			preserve_blank_line: trailing_blanks > 0,
			is_last,
		});
	}

	Some(chunks)
}

/// Detect whether `content` uses CRLF line endings so inter-chunk separators
/// match the file's style.
pub fn line_ending_str(content: &str) -> &'static str {
	if content.contains("\r\n") {
		"\r\n"
	} else {
		"\n"
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_pp_branch_product_nested_elifs() {
		let code = "\
#ifndef GUARD_H
#define GUARD_H
#ifdef A
#define X 1
#elif defined(B)
#ifdef C
#define X 2
#elif defined(D)
#define X 3
#else
#define X 4
#endif
#elif defined(E)
#define X 5
#elif defined(F)
#define X 6
#endif
#endif
";
		// level 0: 1, level 1: 4, level 2: 3 -> product = 12
		assert_eq!(pp_branch_product(code), 12);
	}

	#[test]
	fn test_might_be_objc_header() {
		assert!(!might_be_objc_header(
			"#ifndef FOO_H\n#define FOO_H\n#include <cstdint>\nuint64_t x = UINT64_MAX;\n#endif\n"
		));
		assert!(might_be_objc_header("@interface Foo : NSObject\n@end\n"));
		assert!(might_be_objc_header("#import <Foundation/Foundation.h>\n"));
		assert!(might_be_objc_header("NSString *foo(void);\n"));
		assert!(might_be_objc_header("typedef NS_ENUM(int, Foo) { A };\n"));
		assert!(might_be_objc_header("CGPoint make_pt(void);\n"));
		assert!(might_be_objc_header("// clang-format Language: ObjC\n"));
	}

	#[test]
	fn test_does_not_split_inside_clang_format_off() {
		let mut code =
			String::from("#ifndef G\n#define G\n// clang-format off\n");
		for i in 0..20 {
			code.push_str(&format!("#if A{i}\nint a{i} = 1;\n#elif B{i}\nint a{i} = 2;\n#elif C{i}\n#if D{i}\nint d{i} = 1;\n#elif E{i}\nint d{i} = 2;\n#else\nint d{i} = 3;\n#endif\n#else\nint a{i} = 4;\n#endif\n\n"));
		}
		code.push_str("// clang-format on\n#endif\n");
		// Entire body is inside `clang-format off`, so no split inside it!
		if let Some(chunks) = plan_chunks(&code) {
			for c in &chunks {
				let off_count = c.body.matches("clang-format off").count();
				let on_count = c.body.matches("clang-format on").count();
				assert_eq!(
					off_count, on_count,
					"split occurred inside clang-format off/on region"
				);
			}
		}
	}
}

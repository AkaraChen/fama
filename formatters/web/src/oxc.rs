//! Unified pure-Rust formatting engine powered by `oxc_formatter_*` (`oxfmt_v0.81.0`).
//!
//! Covers JS, TS, JSX, TSX (with built-in import sorting), JSON, JSONC, JSON5,
//! CSS, SCSS, Less, GraphQL, HTML, Markdown, and YAML, reusing a thread-local
//! `oxc_allocator::Allocator` across files on each Rayon worker thread.

use fama_common::{
	Formatter, IndentStyle as FamaIndentStyle, LineEnding as FamaLineEnding,
	QuoteStyle as FamaQuoteStyle, Semicolons as FamaSemicolons,
	TrailingComma as FamaTrailingComma, CONFIG,
};
use oxc_allocator::{Allocator, ArenaVec};
use oxc_formatter::{
	BracketSpacing as JsBracketSpacing, JsFormatOptions,
	QuoteStyle as JsQuoteStyle, Semicolons as JsSemicolons, SortImportsOptions,
	TrailingCommas as JsTrailingCommas,
};
use oxc_formatter_core::{
	Document, FormatElement, FormatOptions, FormatSession, Group, IndentStyle,
	IndentWidth, InputKind, LineEnding, LineWidth, Tag,
};
use oxc_formatter_css::{
	CssEmbeddedIn, CssFormatOptions, CssVariant, SingleQuote as CssSingleQuote,
	TrailingCommas as CssTrailingCommas,
};
use oxc_formatter_graphql::{
	BracketSpacing as GraphqlBracketSpacing, GraphqlFormatOptions,
};
use oxc_formatter_htmlish::{HtmlishFormatOptions, HtmlishVariant};
use oxc_formatter_json::{
	BracketSpacing as JsonBracketSpacing, JsonFormatOptions, JsonVariant,
	QuoteProps as JsonQuoteProps, SingleQuote as JsonSingleQuote,
	TrailingCommas as JsonTrailingCommas,
};
use oxc_formatter_markdown::{
	MarkdownFormatOptions, ProseWrap as MdProseWrap,
	SingleQuote as MdSingleQuote,
};
use oxc_formatter_yaml::{
	BracketSpacing as YamlBracketSpacing, ProseWrap as YamlProseWrap,
	SingleQuote as YamlSingleQuote, TrailingCommas as YamlTrailingCommas,
	YamlFormatOptions,
};
use oxc_span::SourceType;
use std::cell::RefCell;
use std::path::Path;

const MAX_RETAINED_ALLOCATOR_BYTES: usize = 16 * 1024 * 1024;

thread_local! {
	static OXC_ALLOCATOR: RefCell<Allocator> = RefCell::new(Allocator::new());
}

struct ResetGuard<'a>(&'a mut Allocator);

impl Drop for ResetGuard<'_> {
	fn drop(&mut self) {
		if self.0.capacity() > MAX_RETAINED_ALLOCATOR_BYTES {
			*self.0 = Allocator::new();
		} else {
			self.0.reset();
		}
	}
}

/// Run `f` with a thread-local `oxc_allocator::Allocator` that is reset on exit.
/// Falls back to a stack-local allocator if called re-entrantly on the same thread.
pub(crate) fn with_allocator<R>(f: impl FnOnce(&Allocator) -> R) -> R {
	OXC_ALLOCATOR.with(|cell| {
		if let Ok(mut guard) = cell.try_borrow_mut() {
			let reset_guard = ResetGuard(&mut guard);
			f(reset_guard.0)
		} else {
			let allocator = Allocator::new();
			f(&allocator)
		}
	})
}

/// Formatter implementation for web, style, data, and Markdown files via `oxc_formatter_*`.
pub struct OxcFormatter;

impl Formatter for OxcFormatter {
	fn name(&self) -> &'static str {
		"oxc"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&[
			"js", "cjs", "mjs", "ts", "mts", "cts", "jsx", "mjsx", "cjsx",
			"tsx", "mtsx", "ctsx", "json", "jsonc", "html", "htm", "graphql",
			"gql", "css", "scss", "less", "md", "markdown", "yaml", "yml",
		]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_file(content, path)
	}
}

const OXC_INDENT_STYLE: IndentStyle = match CONFIG.indent_style {
	FamaIndentStyle::Spaces => IndentStyle::Space,
	FamaIndentStyle::Tabs => IndentStyle::Tab,
};

const OXC_LINE_ENDING: LineEnding = match CONFIG.line_ending {
	FamaLineEnding::Lf => LineEnding::Lf,
	FamaLineEnding::Crlf => LineEnding::Crlf,
};

const OXC_SINGLE_QUOTE: bool =
	matches!(CONFIG.quote_style, FamaQuoteStyle::Single);

const OXC_JS_QUOTE_STYLE: JsQuoteStyle = match CONFIG.quote_style {
	FamaQuoteStyle::Single => JsQuoteStyle::Single,
	FamaQuoteStyle::Double => JsQuoteStyle::Double,
};

const OXC_JS_TRAILING_COMMAS: JsTrailingCommas = match CONFIG.trailing_comma {
	FamaTrailingComma::All => JsTrailingCommas::All,
	FamaTrailingComma::None => JsTrailingCommas::None,
};

const OXC_JS_SEMICOLONS: JsSemicolons = match CONFIG.semicolons {
	FamaSemicolons::Always => JsSemicolons::Always,
	FamaSemicolons::AsNeeded => JsSemicolons::AsNeeded,
};

fn oxc_indent_width() -> IndentWidth {
	IndentWidth::try_from(CONFIG.indent_width).unwrap_or_default()
}

fn oxc_line_width() -> LineWidth {
	LineWidth::try_from(CONFIG.line_width).unwrap_or_default()
}

fn line_width_from_hint(print_width: usize) -> LineWidth {
	if print_width == 0 {
		oxc_line_width()
	} else {
		let clamped =
			u16::try_from(print_width.min(usize::from(LineWidth::MAX)))
				.unwrap_or(LineWidth::MAX)
				.max(LineWidth::MIN);
		LineWidth::try_from(clamped).unwrap_or_else(|_| oxc_line_width())
	}
}

pub(crate) fn js_format_options(should_sort_imports: bool) -> JsFormatOptions {
	JsFormatOptions {
		indent_style: OXC_INDENT_STYLE,
		indent_width: oxc_indent_width(),
		line_ending: OXC_LINE_ENDING,
		line_width: oxc_line_width(),
		quote_style: OXC_JS_QUOTE_STYLE,
		jsx_quote_style: JsQuoteStyle::Double,
		trailing_commas: OXC_JS_TRAILING_COMMAS,
		semicolons: OXC_JS_SEMICOLONS,
		bracket_spacing: JsBracketSpacing::from(CONFIG.bracket_spacing),
		sort_imports: should_sort_imports.then(SortImportsOptions::default),
		..JsFormatOptions::default()
	}
}

fn source_type_for_path(path: &Path, fallback: SourceType) -> SourceType {
	if let Ok(st) = SourceType::from_path(path) {
		return st;
	}
	match path.extension().and_then(|e| e.to_str()) {
		Some("mjsx") => SourceType::mjs().with_jsx(true),
		Some("cjsx") => SourceType::cjs().with_jsx(true),
		Some("mtsx") => SourceType::from_extension("mts")
			.unwrap_or_else(|_| SourceType::tsx())
			.with_jsx(true),
		Some("ctsx") => SourceType::from_extension("cts")
			.unwrap_or_else(|_| SourceType::tsx())
			.with_jsx(true),
		_ => fallback,
	}
}

fn format_js_with_options(
	source: &str,
	source_type: SourceType,
	options: JsFormatOptions,
	file_type_name: &str,
) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}
	with_allocator(|allocator| {
		let formatted =
			oxc_formatter::format(allocator, source, source_type, options)
				.map_err(|e| format!("Parse error in {file_type_name}: {e}"))?;
		formatted
			.print()
			.map(|p| p.into_code())
			.map_err(|e| format!("Print error in {file_type_name}: {e}"))
	})
}

pub(crate) fn format_embedded_js(
	source: &str,
	source_type: SourceType,
	print_width: usize,
	in_attr: bool,
) -> Result<String, String> {
	let quote_style = if in_attr {
		OXC_JS_QUOTE_STYLE.other()
	} else {
		OXC_JS_QUOTE_STYLE
	};
	let mut options = js_format_options(!in_attr);
	options.line_width = line_width_from_hint(print_width);
	options.quote_style = quote_style;

	format_js_with_options(source, source_type, options, "embedded script")
}

pub fn format_javascript(source: &str, file_path: &str) -> Result<String, String> {
	let st = source_type_for_path(Path::new(file_path), SourceType::mjs());
	format_js_with_options(source, st, js_format_options(true), "JavaScript")
}

pub fn format_typescript(source: &str, file_path: &str) -> Result<String, String> {
	let st = source_type_for_path(Path::new(file_path), SourceType::ts());
	format_js_with_options(source, st, js_format_options(true), "TypeScript")
}

pub fn format_jsx(source: &str, file_path: &str) -> Result<String, String> {
	let st = source_type_for_path(Path::new(file_path), SourceType::jsx());
	format_js_with_options(source, st, js_format_options(true), "JSX")
}

pub fn format_tsx(source: &str, file_path: &str) -> Result<String, String> {
	let st = source_type_for_path(Path::new(file_path), SourceType::tsx());
	format_js_with_options(source, st, js_format_options(true), "TSX")
}

fn json_format_options(variant: JsonVariant) -> JsonFormatOptions {
	JsonFormatOptions {
		indent_style: OXC_INDENT_STYLE,
		indent_width: oxc_indent_width(),
		line_width: oxc_line_width(),
		line_ending: OXC_LINE_ENDING,
		variant,
		bracket_spacing: JsonBracketSpacing::from(CONFIG.bracket_spacing),
		trailing_commas: match CONFIG.trailing_comma {
			FamaTrailingComma::All => JsonTrailingCommas::Always,
			FamaTrailingComma::None => JsonTrailingCommas::Never,
		},
		single_quote: JsonSingleQuote::from(OXC_SINGLE_QUOTE),
		quote_props: JsonQuoteProps::AsNeeded,
		..JsonFormatOptions::default()
	}
}

fn format_json_with_options(
	source: &str,
	options: JsonFormatOptions,
	label: &str,
) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}
	with_allocator(|allocator| {
		let formatted = oxc_formatter_json::format(allocator, source, options)
			.map_err(|e| format!("{label} parse error: {e}"))?;
		formatted
			.print()
			.map(|p| p.into_code())
			.map_err(|e| format!("{label} print error: {e}"))
	})
}

pub fn format_json(source: &str, _file_path: &str) -> Result<String, String> {
	format_json_with_options(source, json_format_options(JsonVariant::Json), "JSON")
}

pub fn format_jsonc(source: &str, _file_path: &str) -> Result<String, String> {
	format_json_with_options(
		source,
		json_format_options(JsonVariant::Jsonc),
		"JSONC",
	)
}

pub fn format_json5(source: &str, _file_path: &str) -> Result<String, String> {
	format_json_with_options(
		source,
		json_format_options(JsonVariant::Json5),
		"JSON5",
	)
}

pub(crate) fn format_embedded_json(
	source: &str,
	allow_comments: bool,
	print_width: usize,
) -> Result<String, String> {
	let variant = if allow_comments {
		JsonVariant::Jsonc
	} else {
		JsonVariant::Json
	};
	let mut options = json_format_options(variant);
	options.line_width = line_width_from_hint(print_width);
	format_json_with_options(source, options, "embedded JSON")
}

fn css_format_options(variant: CssVariant) -> CssFormatOptions {
	CssFormatOptions {
		indent_style: OXC_INDENT_STYLE,
		indent_width: oxc_indent_width(),
		line_width: oxc_line_width(),
		line_ending: OXC_LINE_ENDING,
		variant,
		single_quote: CssSingleQuote::from(OXC_SINGLE_QUOTE),
		trailing_commas: match CONFIG.trailing_comma {
			FamaTrailingComma::All => CssTrailingCommas::Always,
			FamaTrailingComma::None => CssTrailingCommas::Never,
		},
		sort_tailwindcss: false,
	}
}

fn format_css_with_options(
	source: &str,
	options: CssFormatOptions,
	label: &str,
) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}
	with_allocator(|allocator| {
		let formatted = oxc_formatter_css::format(allocator, source, options)
			.map_err(|e| format!("{label} parse error: {e}"))?;
		formatted
			.print()
			.map(|p| p.into_code())
			.map_err(|e| format!("{label} print error: {e}"))
	})
}

pub fn format_css(source: &str, _file_path: &str) -> Result<String, String> {
	format_css_with_options(source, css_format_options(CssVariant::Css), "CSS")
}

pub fn format_scss(source: &str, _file_path: &str) -> Result<String, String> {
	format_css_with_options(source, css_format_options(CssVariant::Scss), "SCSS")
}

pub fn format_less(source: &str, _file_path: &str) -> Result<String, String> {
	format_css_with_options(source, css_format_options(CssVariant::Less), "LESS")
}

pub(crate) fn format_embedded_style(
	source: &str,
	variant: CssVariant,
	print_width: usize,
	in_attr: bool,
) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}
	let mut options = css_format_options(variant);
	options.line_width = line_width_from_hint(print_width);

	if !in_attr {
		return format_css_with_options(source, options, "embedded style");
	}

	options.single_quote = CssSingleQuote::from(!OXC_SINGLE_QUOTE);
	with_allocator(|allocator| {
		let session = FormatSession::new(allocator, InputKind::Fragment);
		let embedded = oxc_formatter_css::format_to_ir(
			&session,
			source,
			options,
			Some(CssEmbeddedIn::HtmlStyleAttribute),
		)
		.map_err(|e| format!("Style attribute parse error: {e}"))?;

		let mut elements =
			ArenaVec::with_capacity_in(embedded.ir.len() + 2, &allocator);
		elements.push(FormatElement::Tag(Tag::StartGroup(Group::new())));
		elements.extend(embedded.ir);
		elements.push(FormatElement::Tag(Tag::EndGroup));

		Document::new(elements, Vec::new())
			.print(source.len(), options.as_print_options())
			.map(|p| p.into_code())
			.map_err(|e| format!("Style attribute print error: {e}"))
	})
}

pub fn format_html(source: &str, _file_path: &str) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}
	let options = HtmlishFormatOptions {
		indent_style: OXC_INDENT_STYLE,
		indent_width: oxc_indent_width(),
		line_width: oxc_line_width(),
		line_ending: OXC_LINE_ENDING,
		variant: HtmlishVariant::Html,
		..HtmlishFormatOptions::default()
	};
	with_allocator(|allocator| {
		let formatted =
			oxc_formatter_htmlish::format(allocator, source, options)
				.map_err(|e| format!("HTML parse error: {e}"))?;
		formatted
			.print()
			.map(|p| p.into_code())
			.map_err(|e| format!("HTML print error: {e}"))
	})
}

pub fn format_graphql(
	source: &str,
	_file_path: &str,
) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}
	let options = GraphqlFormatOptions {
		indent_style: OXC_INDENT_STYLE,
		indent_width: oxc_indent_width(),
		line_width: oxc_line_width(),
		line_ending: OXC_LINE_ENDING,
		bracket_spacing: GraphqlBracketSpacing::from(CONFIG.bracket_spacing),
	};
	with_allocator(|allocator| {
		let formatted =
			oxc_formatter_graphql::format(allocator, source, options)
				.map_err(|e| format!("GraphQL parse error: {e}"))?;
		formatted
			.print()
			.map(|p| p.into_code())
			.map_err(|e| format!("GraphQL print error: {e}"))
	})
}

pub fn format_markdown(
	source: &str,
	_file_path: &str,
) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}
	let options = MarkdownFormatOptions {
		indent_style: OXC_INDENT_STYLE,
		indent_width: oxc_indent_width(),
		line_width: oxc_line_width(),
		line_ending: OXC_LINE_ENDING,
		prose_wrap: MdProseWrap::Preserve,
		single_quote: MdSingleQuote::from(OXC_SINGLE_QUOTE),
	};
	with_allocator(|allocator| {
		let formatted =
			oxc_formatter_markdown::format(allocator, source, options)
				.map_err(|e| format!("Markdown formatting error: {e}"))?;
		formatted
			.print()
			.map(|p| p.into_code())
			.map_err(|e| format!("Markdown print error: {e}"))
	})
}

pub fn format_yaml(source: &str, _file_path: &str) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}
	let options = YamlFormatOptions {
		indent_style: OXC_INDENT_STYLE,
		indent_width: oxc_indent_width(),
		line_width: oxc_line_width(),
		line_ending: OXC_LINE_ENDING,
		prose_wrap: YamlProseWrap::Preserve,
		single_quote: YamlSingleQuote::from(OXC_SINGLE_QUOTE),
		bracket_spacing: YamlBracketSpacing::from(CONFIG.bracket_spacing),
		trailing_commas: match CONFIG.trailing_comma {
			FamaTrailingComma::All => YamlTrailingCommas::Always,
			FamaTrailingComma::None => YamlTrailingCommas::Never,
		},
	};
	with_allocator(|allocator| {
		let formatted = oxc_formatter_yaml::format(allocator, source, options)
			.map_err(|e| format!("YAML formatting error: {e}"))?;
		formatted
			.print()
			.map(|p| p.into_code())
			.map_err(|e| format!("YAML print error: {e}"))
	})
}

pub fn format_file(source: &str, path: &Path) -> Result<String, String> {
	let file_path = path.to_str().unwrap_or("");
	match path.extension().and_then(|e| e.to_str()) {
		Some("js" | "cjs" | "mjs") => format_javascript(source, file_path),
		Some("ts" | "mts" | "cts") => format_typescript(source, file_path),
		Some("jsx" | "mjsx" | "cjsx") => format_jsx(source, file_path),
		Some("tsx" | "mtsx" | "ctsx") => format_tsx(source, file_path),
		Some("json") => format_json(source, file_path),
		Some("jsonc") => format_jsonc(source, file_path),
		Some("json5") => format_json5(source, file_path),
		Some("html" | "htm") => format_html(source, file_path),
		Some("graphql" | "gql") => format_graphql(source, file_path),
		Some("css") => format_css(source, file_path),
		Some("scss") => format_scss(source, file_path),
		Some("less") => format_less(source, file_path),
		Some("md" | "markdown") => format_markdown(source, file_path),
		Some("yaml" | "yml") => format_yaml(source, file_path),
		_ => Err(format!("File {} is not supported by oxc", path.display())),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_format_javascript() {
		let source = "const   x   =   1;";
		let result = format_javascript(source, "test.js").unwrap();
		assert!(result.contains("x = 1"));
	}

	#[test]
	fn test_format_typescript() {
		let source = "const   x: number   =   1;";
		let result = format_typescript(source, "test.ts").unwrap();
		assert!(result.contains("x: number") && result.contains("1"));
	}

	#[test]
	fn test_format_html() {
		let source = "<html><body></body></html>";
		let result = format_html(source, "test.html").unwrap();
		assert!(result.contains("<html>") || result.contains("<body>"));
	}

	#[test]
	fn test_format_file_with_javascript() {
		let source = "const   x   =   1;";
		let result = format_file(source, Path::new("test.js")).unwrap();
		assert!(result.contains("x = 1"));
	}

	#[test]
	fn test_format_file_with_unsupported_type() {
		let source = "test";
		for path in ["test.sass", "test.astro", "test.vue", "test.svelte"] {
			let result = format_file(source, Path::new(path));
			assert!(result.is_err(), "oxc should not claim {path}");
		}
	}

	#[test]
	fn test_format_json() {
		let source = r#"{"name":"test","value":1}"#;
		let result = format_json(source, "test.json").unwrap();
		assert!(result.contains("\"name\""));
		assert!(result.contains("\"test\""));
		assert!(result.ends_with('\n'), "JSON should end with newline");
	}

	#[test]
	fn test_format_file_with_json() {
		let source = r#"{"key":"value"}"#;
		let result = format_file(source, Path::new("test.json")).unwrap();
		assert!(result.contains("\"key\""));
	}

	#[test]
	fn test_format_json_with_comments() {
		let source = r#"{
  // This is a comment
  "name": "test",
  "value": 1
}"#;
		let result = format_file(source, Path::new("test.json")).unwrap();
		assert!(result.contains("\"name\""));
		assert!(result.contains("// This is a comment"));
	}

	#[test]
	fn test_format_graphql() {
		let source = "query   GetUser($id:ID!){user(id:$id){name}}";
		let result = format_graphql(source, "query.graphql").unwrap();
		assert!(result.contains("query GetUser($id: ID!)"), "{result}");
		assert!(result.contains("user(id: $id)"), "{result}");
	}

	#[test]
	fn test_format_css_scss_less() {
		let css = format_css("body{margin:0;padding:0;}", "test.css").unwrap();
		assert!(css.contains("\tmargin: 0;"), "{css}");
		assert!(css.contains("\tpadding: 0;"), "{css}");

		let scss = format_scss(".foo{margin:0;}", "test.scss").unwrap();
		assert!(scss.contains("\tmargin: 0;"), "{scss}");

		let less = format_less(".foo{margin:0;}", "test.less").unwrap();
		assert!(less.contains("\tmargin: 0;"), "{less}");
	}

	#[test]
	fn test_format_markdown_and_yaml() {
		let md = format_markdown("#   Hello World", "test.md").unwrap();
		assert_eq!(md, "# Hello World\n");

		let yaml = format_yaml("name:   test\nage: 30", "test.yaml").unwrap();
		assert!(yaml.contains("name: test"), "{yaml}");
		assert!(yaml.contains("age: 30"), "{yaml}");
	}

	#[test]
	fn test_sort_imports_javascript() {
		let source = r#"import z from "./local";
import a from "package-a";
import b from "package-b";
"#;
		let result = format_javascript(source, "test.js").unwrap();
		let a_pos = result.find("package-a").unwrap();
		let b_pos = result.find("package-b").unwrap();
		let local_pos = result.find("./local").unwrap();
		assert!(
			a_pos < local_pos && b_pos < local_pos,
			"Package imports should come before relative imports. Got: {result}"
		);
	}

	#[test]
	fn test_sort_imports_typescript() {
		let source = r#"import { Component } from "./Component";
import type { Props } from "./types";
import React from "react";
import path from "node:path";
"#;
		let result = format_typescript(source, "test.ts").unwrap();
		let node_pos = result.find("node:path").unwrap();
		let react_pos = result.find("react").unwrap();
		let component_pos = result.find("./Component").unwrap();
		assert!(
			node_pos < react_pos,
			"node: imports should come before package imports. Got: {result}"
		);
		assert!(
			react_pos < component_pos,
			"Package imports should come before relative imports. Got: {result}"
		);
	}

	#[test]
	fn test_format_typescript_and_jsx_variants() {
		for (path, src) in [
			("mod.cts", "const x:number=1;"),
			("mod.mts", "const x:number=1;"),
			("comp.cjsx", "const el=<div />;"),
			("comp.mtsx", "const el:unknown=<div />;"),
			("comp.ctsx", "const el:unknown=<div />;"),
		] {
			let formatted = format_file(src, Path::new(path)).expect(path);
			assert!(
				formatted.contains("const "),
				"unexpected output for {path}: {formatted}"
			);
		}
	}

	#[test]
	fn test_sort_imports_with_side_effects() {
		let source = r#"import "./polyfill";
import a from "package-a";
"#;
		let result = format_javascript(source, "test.js").unwrap();
		let polyfill_pos = result.find("polyfill").unwrap();
		let a_pos = result.find("package-a").unwrap();
		assert!(
			polyfill_pos < a_pos,
			"Side-effect imports should maintain their position. Got: {result}"
		);
	}

	#[test]
	fn test_top_level_return_allowed() {
		let source = "if (!ok) return Astro.redirect('/login');";
		let result = format_typescript(source, "frontmatter.ts").unwrap();
		assert!(
			result.contains("return Astro.redirect(\"/login\");"),
			"{result}"
		);
	}
}

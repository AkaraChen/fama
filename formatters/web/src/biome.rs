// biome-js-formatter - Biome formatting module
//
// Provides a unified formatting API for JavaScript, TypeScript, JSX, TSX,
// JSON, JSONC, HTML, and GraphQL using Biome crates.
// Also provides import sorting via Biome's OrganizeImports analyzer rule.

use biome_formatter::{
	BracketSpacing, IndentStyle, IndentWidth, LineEnding, LineWidth, QuoteStyle,
};
use biome_js_formatter::context::trailing_commas::TrailingCommas;
use biome_js_formatter::context::{JsFormatOptions, Semicolons};
use biome_js_syntax::{AnyJsRoot, JsFileSource};

use biome_graphql_parser::parse_graphql;
use biome_html_parser::{parse_html, HtmlParseOptions};
use biome_js_parser::{parse, JsParserOptions};
use biome_json_parser::parse_json;
use biome_json_syntax::JsonFileSource;

use biome_analyze::context::RuleContext;
use biome_analyze::options::{PreferredIndentation, PreferredQuote};
use biome_analyze::{
	ActionCategory, AnalysisFilter, AnalyzerOptions, ControlFlow, Rule,
	RuleCategoriesBuilder, RuleFilter, RuleMeta, ServiceBag, SourceActionKind,
};
use biome_js_analyze::assist::source::organize_imports::OrganizeImports;
use biome_js_analyze::JsAnalyzerServices;
use biome_module_graph::ModuleGraph;
use biome_project_layout::ProjectLayout;
use biome_rowan::AstNode;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use fama_common::{Formatter, CONFIG};

/// Formatter implementation for web and GraphQL files via Biome.
pub struct BiomeFormatter;

impl Formatter for BiomeFormatter {
	fn name(&self) -> &'static str {
		"biome"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&[
			"js", "cjs", "mjs", "ts", "mts", "cts", "jsx", "mjsx", "cjsx",
			"tsx", "mtsx", "ctsx", "json", "jsonc", "html", "htm", "graphql",
			"gql",
		]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_file(content, path)
	}
}

const BIOME_INDENT_STYLE: IndentStyle = match CONFIG.indent_style {
	fama_common::IndentStyle::Spaces => IndentStyle::Space,
	fama_common::IndentStyle::Tabs => IndentStyle::Tab,
};
const BIOME_INDENT_WIDTH: u8 = CONFIG.indent_width;
const BIOME_LINE_WIDTH: u16 = CONFIG.line_width;
const BIOME_LINE_ENDING: LineEnding = match CONFIG.line_ending {
	fama_common::LineEnding::Lf => LineEnding::Lf,
	fama_common::LineEnding::Crlf => LineEnding::Crlf,
};
const BIOME_QUOTE_STYLE: QuoteStyle = match CONFIG.quote_style {
	fama_common::QuoteStyle::Single => QuoteStyle::Single,
	fama_common::QuoteStyle::Double => QuoteStyle::Double,
};
const BIOME_TRAILING_COMMAS: TrailingCommas = match CONFIG.trailing_comma {
	fama_common::TrailingComma::All => TrailingCommas::All,
	fama_common::TrailingComma::None => TrailingCommas::None,
};
const BIOME_SEMICOLONS: Semicolons = match CONFIG.semicolons {
	fama_common::Semicolons::Always => Semicolons::Always,
	fama_common::Semicolons::AsNeeded => Semicolons::AsNeeded,
};
const BIOME_BRACKET_SPACING: bool = CONFIG.bracket_spacing;

static ORGANIZE_IMPORTS_FILTER: [RuleFilter<'static>; 1] = [RuleFilter::Rule(
	"source",
	<OrganizeImports as RuleMeta>::METADATA.name,
)];

static SHARED_MODULE_GRAPH: OnceLock<Arc<ModuleGraph>> = OnceLock::new();
static SHARED_PROJECT_LAYOUT: OnceLock<Arc<ProjectLayout>> = OnceLock::new();

struct DirectOrganizeState {
	services: ServiceBag,
	analyzer_options: AnalyzerOptions,
	rule_options: <OrganizeImports as Rule>::Options,
}

impl Default for DirectOrganizeState {
	fn default() -> Self {
		Self {
			services: ServiceBag::default(),
			analyzer_options: AnalyzerOptions::default(),
			rule_options: Default::default(),
		}
	}
}

thread_local! {
	static DIRECT_ORGANIZE_STATE: DirectOrganizeState = DirectOrganizeState::default();
}

/// Fast path for `OrganizeImports` that invokes the rule directly on the root
/// `JsModule`, avoiding per-file `RuleRegistry` construction, full-file
/// suppression token scanning, and full-AST traversal.
fn sort_imports_direct(root: &AnyJsRoot) -> Option<AnyJsRoot> {
	let AnyJsRoot::JsModule(module) = root else {
		return None;
	};

	DIRECT_ORGANIZE_STATE.with(|state| {
		let ctx = RuleContext::<OrganizeImports>::new(
			module,
			root,
			&state.services,
			&[],
			state.analyzer_options.file_path.as_path(),
			&state.rule_options,
			PreferredQuote::default(),
			PreferredQuote::default(),
			PreferredIndentation::default(),
			None,
			false,
		)
		.ok()?;

		let issues = OrganizeImports::run(&ctx)?;
		let action = OrganizeImports::action(&ctx, &issues)?;
		AnyJsRoot::cast(action.mutation.commit())
	})
}

/// Full analyzer path used only when the source contains `biome-ignore`
/// suppression comments so suppression semantics match Biome identically.
fn sort_imports_via_analyzer(
	root: &AnyJsRoot,
	source_type: JsFileSource,
	file_path: &str,
) -> Option<AnyJsRoot> {
	let categories = RuleCategoriesBuilder::default().with_assist().build();

	let filter = AnalysisFilter {
		categories,
		enabled_rules: Some(&ORGANIZE_IMPORTS_FILTER),
		..AnalysisFilter::default()
	};

	let options = AnalyzerOptions::default().with_file_path(file_path);

	let module_graph =
		SHARED_MODULE_GRAPH.get_or_init(|| Arc::new(ModuleGraph::default()));
	let project_layout =
		SHARED_PROJECT_LAYOUT.get_or_init(|| Arc::new(ProjectLayout::default()));
	let services = JsAnalyzerServices::from((
		module_graph.clone(),
		project_layout.clone(),
		source_type,
	));

	let mut sorted_root: Option<AnyJsRoot> = None;

	let _ = biome_js_analyze::analyze(
		root,
		filter,
		&options,
		&[],
		services,
		|signal| {
			for action in signal.actions() {
				if action.category
					== ActionCategory::Source(SourceActionKind::OrganizeImports)
				{
					let new_syntax = action.mutation.commit();
					if let Some(new_root) = AnyJsRoot::cast(new_syntax) {
						sorted_root = Some(new_root);
					}
				}
			}
			ControlFlow::<()>::Continue(())
		},
	);

	sorted_root
}

fn sort_imports(
	source: &str,
	root: &AnyJsRoot,
	source_type: JsFileSource,
	file_path: &str,
) -> Option<AnyJsRoot> {
	if source.contains("biome-ignore") {
		sort_imports_via_analyzer(root, source_type, file_path)
	} else {
		sort_imports_direct(root)
	}
}

fn line_width_from_hint(print_width: usize) -> LineWidth {
	let width = if print_width == 0 {
		BIOME_LINE_WIDTH
	} else {
		u16::try_from(print_width.min(320)).unwrap_or(320)
	};
	LineWidth::try_from(width)
		.unwrap_or_else(|_| LineWidth::try_from(BIOME_LINE_WIDTH).unwrap())
}

fn build_js_format_options(source_type: JsFileSource) -> JsFormatOptions {
	JsFormatOptions::new(source_type)
		.with_indent_style(BIOME_INDENT_STYLE)
		.with_indent_width(IndentWidth::try_from(BIOME_INDENT_WIDTH).unwrap())
		.with_line_width(LineWidth::try_from(BIOME_LINE_WIDTH).unwrap())
		.with_line_ending(BIOME_LINE_ENDING)
		.with_quote_style(BIOME_QUOTE_STYLE)
		.with_trailing_commas(BIOME_TRAILING_COMMAS)
		.with_semicolons(BIOME_SEMICOLONS)
		.with_bracket_spacing(BracketSpacing::from(BIOME_BRACKET_SPACING))
}

static JS_MODULE_FORMAT_OPTIONS: OnceLock<JsFormatOptions> = OnceLock::new();
static TS_FORMAT_OPTIONS: OnceLock<JsFormatOptions> = OnceLock::new();
static JSX_FORMAT_OPTIONS: OnceLock<JsFormatOptions> = OnceLock::new();
static TSX_FORMAT_OPTIONS: OnceLock<JsFormatOptions> = OnceLock::new();

pub(crate) fn js_format_options(source_type: JsFileSource) -> JsFormatOptions {
	if source_type == JsFileSource::js_module() {
		JS_MODULE_FORMAT_OPTIONS
			.get_or_init(|| build_js_format_options(JsFileSource::js_module()))
			.clone()
	} else if source_type == JsFileSource::ts() {
		TS_FORMAT_OPTIONS
			.get_or_init(|| build_js_format_options(JsFileSource::ts()))
			.clone()
	} else if source_type == JsFileSource::jsx() {
		JSX_FORMAT_OPTIONS
			.get_or_init(|| build_js_format_options(JsFileSource::jsx()))
			.clone()
	} else if source_type == JsFileSource::tsx() {
		TSX_FORMAT_OPTIONS
			.get_or_init(|| build_js_format_options(JsFileSource::tsx()))
			.clone()
	} else {
		build_js_format_options(source_type)
	}
}

fn format_js_with_options(
	source: &str,
	file_path: &str,
	source_type: JsFileSource,
	options: JsFormatOptions,
	should_sort_imports: bool,
	file_type_name: &str,
) -> Result<String, String> {
	let parsed = parse(source, source_type, JsParserOptions::default());

	if parsed.has_errors() {
		return Err(format!("Parse errors in {file_type_name} file"));
	}

	let root = parsed.tree();
	// Every import/export clause handled by OrganizeImports (`import ... from`,
	// `export ... from`) requires a `from` token; bare `import "x"` is never
	// modified on its own.
	let sorted = if should_sort_imports && source.contains("from") {
		sort_imports(source, &root, source_type, file_path)
	} else {
		None
	};
	let syntax = match &sorted {
		Some(sorted_root) => sorted_root.syntax(),
		None => root.syntax(),
	};

	let formatted = biome_js_formatter::format_node(options, syntax)
		.map_err(|e| format!("Format error: {e:?}"))?;

	formatted
		.print()
		.map(|p| p.into_code())
		.map_err(|e| format!("Print error: {e:?}"))
}

fn format_js_family(
	source: &str,
	file_path: &str,
	source_type: JsFileSource,
	file_type_name: &str,
) -> Result<String, String> {
	format_js_with_options(
		source,
		file_path,
		source_type,
		js_format_options(source_type),
		true,
		file_type_name,
	)
}

pub(crate) fn format_embedded_js(
	source: &str,
	file_path: &str,
	source_type: JsFileSource,
	print_width: usize,
	in_attr: bool,
) -> Result<String, String> {
	let quote_style = if in_attr {
		match CONFIG.quote_style {
			fama_common::QuoteStyle::Double => QuoteStyle::Single,
			fama_common::QuoteStyle::Single => QuoteStyle::Double,
		}
	} else {
		BIOME_QUOTE_STYLE
	};
	let options = js_format_options(source_type)
		.with_line_width(line_width_from_hint(print_width))
		.with_quote_style(quote_style);

	format_js_with_options(
		source,
		file_path,
		source_type,
		options,
		!in_attr,
		"embedded script",
	)
}

pub fn format_javascript(source: &str, file_path: &str) -> Result<String, String> {
	format_js_family(source, file_path, JsFileSource::js_module(), "JavaScript")
}

pub fn format_typescript(source: &str, file_path: &str) -> Result<String, String> {
	format_js_family(source, file_path, JsFileSource::ts(), "TypeScript")
}

pub fn format_jsx(source: &str, file_path: &str) -> Result<String, String> {
	format_js_family(source, file_path, JsFileSource::jsx(), "JSX")
}

pub fn format_tsx(source: &str, file_path: &str) -> Result<String, String> {
	format_js_family(source, file_path, JsFileSource::tsx(), "TSX")
}

static JSON_FORMAT_OPTIONS: OnceLock<
	biome_json_formatter::context::JsonFormatOptions,
> = OnceLock::new();
static JSONC_FORMAT_OPTIONS: OnceLock<
	biome_json_formatter::context::JsonFormatOptions,
> = OnceLock::new();
static HTML_FORMAT_OPTIONS: OnceLock<
	biome_html_formatter::context::HtmlFormatOptions,
> = OnceLock::new();
static GRAPHQL_FORMAT_OPTIONS: OnceLock<
	biome_graphql_formatter::context::GraphqlFormatOptions,
> = OnceLock::new();

fn build_json_format_options(
	source_type: JsonFileSource,
) -> biome_json_formatter::context::JsonFormatOptions {
	biome_json_formatter::context::JsonFormatOptions::new(source_type)
		.with_indent_style(BIOME_INDENT_STYLE)
		.with_indent_width(IndentWidth::try_from(BIOME_INDENT_WIDTH).unwrap())
		.with_line_width(LineWidth::try_from(BIOME_LINE_WIDTH).unwrap())
		.with_line_ending(BIOME_LINE_ENDING)
}

fn cached_json_options(
	allow_comments: bool,
) -> biome_json_formatter::context::JsonFormatOptions {
	if allow_comments {
		JSONC_FORMAT_OPTIONS
			.get_or_init(|| {
				build_json_format_options(JsonFileSource::json_allow_comments(
					"jsonc",
				))
			})
			.clone()
	} else {
		JSON_FORMAT_OPTIONS
			.get_or_init(|| build_json_format_options(JsonFileSource::json()))
			.clone()
	}
}

pub fn format_json(source: &str, _file_path: &str) -> Result<String, String> {
	format_json_internal(source, cached_json_options(false), false)
}

pub fn format_jsonc(source: &str, _file_path: &str) -> Result<String, String> {
	format_json_internal(source, cached_json_options(true), true)
}

pub(crate) fn format_embedded_json(
	source: &str,
	allow_comments: bool,
	print_width: usize,
) -> Result<String, String> {
	let line_width = line_width_from_hint(print_width);
	if allow_comments {
		let options = cached_json_options(true).with_line_width(line_width);
		format_json_internal(source, options, true)
	} else {
		let json_options =
			cached_json_options(false).with_line_width(line_width);
		format_json_internal(source, json_options, false).or_else(|_| {
			let jsonc_options =
				cached_json_options(true).with_line_width(line_width);
			format_json_internal(source, jsonc_options, true)
		})
	}
}

fn format_json_internal(
	source: &str,
	options: biome_json_formatter::context::JsonFormatOptions,
	allow_comments: bool,
) -> Result<String, String> {
	use biome_json_parser::JsonParserOptions;

	let parser_options = if allow_comments {
		JsonParserOptions::default().with_allow_comments()
	} else {
		JsonParserOptions::default()
	};

	let parsed = parse_json(source, parser_options);

	if parsed.has_errors() {
		return Err("Parse errors in JSON file".to_string());
	}

	let syntax = parsed.syntax();

	let formatted = biome_json_formatter::format_node(options, &syntax)
		.map_err(|e| format!("Format error: {e:?}"))?;

	formatted
		.print()
		.map(|p| p.into_code())
		.map_err(|e| format!("Print error: {e:?}"))
}

pub fn format_html(source: &str, _file_path: &str) -> Result<String, String> {
	let options = HTML_FORMAT_OPTIONS
		.get_or_init(|| {
			biome_html_formatter::context::HtmlFormatOptions::default()
				.with_indent_style(BIOME_INDENT_STYLE)
				.with_indent_width(
					IndentWidth::try_from(BIOME_INDENT_WIDTH).unwrap(),
				)
				.with_line_width(LineWidth::try_from(BIOME_LINE_WIDTH).unwrap())
		})
		.clone();

	let parsed = parse_html(source, HtmlParseOptions::default());

	if parsed.has_errors() {
		return Err("Parse errors in HTML file".to_string());
	}

	let syntax = parsed.syntax();

	let formatted = biome_html_formatter::format_node(options, &syntax, false)
		.map_err(|e| format!("Format error: {e:?}"))?;

	formatted
		.print()
		.map(|p| p.into_code())
		.map_err(|e| format!("Print error: {e:?}"))
}

pub fn format_graphql(
	source: &str,
	_file_path: &str,
) -> Result<String, String> {
	let options = GRAPHQL_FORMAT_OPTIONS
		.get_or_init(|| {
			biome_graphql_formatter::context::GraphqlFormatOptions::default()
				.with_indent_style(BIOME_INDENT_STYLE)
				.with_indent_width(
					IndentWidth::try_from(BIOME_INDENT_WIDTH).unwrap(),
				)
				.with_line_width(LineWidth::try_from(BIOME_LINE_WIDTH).unwrap())
				.with_line_ending(BIOME_LINE_ENDING)
		})
		.clone();

	let parsed = parse_graphql(source);

	if parsed.has_errors() {
		return Err("Parse errors in GraphQL file".to_string());
	}

	let syntax = parsed.syntax();

	let formatted = biome_graphql_formatter::format_node(options, &syntax)
		.map_err(|e| format!("Format error: {e:?}"))?;

	formatted
		.print()
		.map(|p| p.into_code())
		.map_err(|e| format!("Print error: {e:?}"))
}

pub fn format_file(source: &str, path: &Path) -> Result<String, String> {
	let file_path = path.to_str().unwrap_or("");
	match path.extension().and_then(|e| e.to_str()) {
		Some("js" | "cjs" | "mjs") => format_javascript(source, file_path),
		Some("ts" | "mts" | "cts") => format_typescript(source, file_path),
		Some("jsx" | "mjsx" | "cjsx") => format_jsx(source, file_path),
		Some("tsx" | "mtsx" | "ctsx") => format_tsx(source, file_path),
		Some("json") => match format_json(source, file_path) {
			Ok(result) => Ok(result),
			Err(_) => format_jsonc(source, file_path),
		},
		Some("jsonc") => format_jsonc(source, file_path),
		Some("html" | "htm") => format_html(source, file_path),
		Some("graphql" | "gql") => format_graphql(source, file_path),
		_ => Err(format!(
			"File {} is not supported by biome",
			path.display()
		)),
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
		for path in ["test.css", "test.astro", "test.vue", "test.svelte"] {
			let result = format_file(source, Path::new(path));
			assert!(result.is_err(), "biome should not claim {path}");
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
	fn test_format_json_with_comments_fallback() {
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
			"Package imports should come before relative imports. Got: {}",
			result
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
			"node: imports should come before package imports. Got: {}",
			result
		);
		assert!(
			react_pos < component_pos,
			"Package imports should come before relative imports. Got: {}",
			result
		);
	}

	#[test]
	fn test_sort_named_specifiers() {
		let source = r#"import { z, a, m, B } from "package";
"#;
		let result = format_javascript(source, "test.js").unwrap();
		let a_pos = result.find(" a,").unwrap();
		let b_pos = result.find(" B,").unwrap();
		let m_pos = result.find(" m,").unwrap();
		let z_pos = result.find(" z ").unwrap();
		assert!(
			a_pos < b_pos && b_pos < m_pos && m_pos < z_pos,
			"Named specifiers should be sorted (a, B, m, z). Got: {}",
			result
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
			let formatted =
				format_file(src, Path::new(path)).expect(path);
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
			"Side-effect imports should maintain their position. Got: {}",
			result
		);
	}

	#[test]
	fn test_sort_imports_direct_matches_analyzer() {
		let cases = [
			(
				JsFileSource::ts(),
				"import z from \"./local\";\nimport a from \"pkg-a\";\nimport { c, a as a1, b } from \"pkg-b\";\nexport { z1, a1 as a2 } from \"./re\";\nexport * from \"node:fs\";\nconst x = 1;\n",
			),
			(
				JsFileSource::js_module(),
				"import \"./polyfill\";\nimport b from \"b\";\nimport a from \"a\";\n",
			),
			(
				JsFileSource::tsx(),
				"import type { B, A } from \"./types\";\nimport React from \"react\";\nexport const App = () => <div />;\n",
			),
			(
				JsFileSource::js_module(),
				"import a from \"a\";\nimport b from \"b\";\nexport const alreadySorted = a + b;\n",
			),
		];

		for (source_type, src) in cases {
			let parsed = parse(src, source_type, JsParserOptions::default());
			assert!(!parsed.has_errors(), "parse error on test case:\n{src}");
			let root = parsed.tree();

			let direct = sort_imports_direct(&root)
				.map(|r| r.syntax().to_string());
			let via_analyzer =
				sort_imports_via_analyzer(&root, source_type, "test.ts")
					.map(|r| r.syntax().to_string());
			assert_eq!(
				direct, via_analyzer,
				"direct OrganizeImports diverged from full analyzer on:\n{src}"
			);
		}
	}

	#[test]
	fn test_sort_imports_respects_biome_ignore_suppression() {
		let source = "// biome-ignore assist/source/organizeImports: keep order\nimport z from \"./local\";\nimport a from \"package-a\";\n";
		let result = format_typescript(source, "test.ts").unwrap();
		let local_pos = result.find("./local").unwrap();
		let pkg_pos = result.find("package-a").unwrap();
		assert!(
			local_pos < pkg_pos,
			"biome-ignore suppression should preserve import order. Got:\n{result}"
		);
	}
}

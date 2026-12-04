//! Web component and template formatter (Astro, Vue, Svelte, Jinja2, Twig,
//! Nunjucks, Mustache, Handlebars, Vento) via `markup_fmt`, with embedded
//! script/style/data formatting delegated to Fama's native web formatters.

use fama_common::{Formatter, IndentStyle, LineEnding, QuoteStyle, CONFIG};
use markup_fmt::config::{
	FormatOptions, LanguageOptions, LayoutOptions, LineBreak, Quotes,
	ScriptFormatter,
};
use markup_fmt::{format_text, Hints, Language};
use oxc_formatter_css::CssVariant;
use oxc_span::SourceType;
use std::borrow::Cow;
use std::path::Path;
use std::sync::OnceLock;

/// Formatter implementation for Astro, Vue, Svelte, and template markup
/// languages via `markup_fmt`.
pub struct MarkupFormatter;

impl Formatter for MarkupFormatter {
	fn name(&self) -> &'static str {
		"markup"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&[
			"astro",
			"vue",
			"svelte",
			"jinja",
			"jinja2",
			"j2",
			"njk",
			"twig",
			"hbs",
			"mustache",
			"vto",
		]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_markup(content, path)
	}
}

fn options() -> &'static FormatOptions {
	static CFG: OnceLock<FormatOptions> = OnceLock::new();
	CFG.get_or_init(|| FormatOptions {
		layout: LayoutOptions {
			print_width: CONFIG.line_width as usize,
			use_tabs: matches!(CONFIG.indent_style, IndentStyle::Tabs),
			indent_width: CONFIG.indent_width as usize,
			line_break: match CONFIG.line_ending {
				LineEnding::Lf => LineBreak::Lf,
				LineEnding::Crlf => LineBreak::Crlf,
			},
		},
		language: LanguageOptions {
			quotes: match CONFIG.quote_style {
				QuoteStyle::Double => Quotes::Double,
				QuoteStyle::Single => Quotes::Single,
			},
			script_formatter: Some(ScriptFormatter::Biome),
			..LanguageOptions::default()
		},
	})
}

fn language_for_path(path: &Path) -> Result<Language, String> {
	match path.extension().and_then(|e| e.to_str()) {
		Some("astro") => Ok(Language::Astro),
		Some("vue") => Ok(Language::Vue),
		Some("svelte") => Ok(Language::Svelte),
		Some("jinja" | "jinja2" | "j2" | "njk" | "twig") => Ok(Language::Jinja),
		Some("hbs" | "mustache") => Ok(Language::Mustache),
		Some("vto") => Ok(Language::Vento),
		_ => Err(format!(
			"File {} is not supported by markup_fmt",
			path.display()
		)),
	}
}

fn format_embedded_code<'a>(
	code: &'a str,
	hints: Hints<'_>,
	file_path: &str,
) -> Result<Cow<'a, str>, anyhow::Error> {
	if code.trim().is_empty() {
		return Ok(Cow::Borrowed(""));
	}

	let ext = hints.ext.to_ascii_lowercase();
	let formatted = match ext.as_str() {
		"js" | "mjs" | "cjs" | "javascript" => crate::oxc::format_embedded_js(
			code,
			SourceType::mjs(),
			hints.print_width,
			hints.attr,
		),
		"ts" | "mts" | "cts" | "typescript" => crate::oxc::format_embedded_js(
			code,
			SourceType::ts(),
			hints.print_width,
			hints.attr,
		),
		"jsx" | "mjsx" | "cjsx" => crate::oxc::format_embedded_js(
			code,
			SourceType::jsx(),
			hints.print_width,
			hints.attr,
		),
		"tsx" | "mtsx" | "ctsx" => crate::oxc::format_embedded_js(
			code,
			SourceType::tsx(),
			hints.print_width,
			hints.attr,
		),
		"json" => crate::oxc::format_embedded_json(
			code,
			false,
			hints.print_width,
		),
		"jsonc" => crate::oxc::format_embedded_json(
			code,
			true,
			hints.print_width,
		),
		"json5" => crate::json5::format_json5(code, Path::new("embedded.json5")),
		"css" | "pcss" | "postcss" => crate::oxc::format_embedded_style(
			code,
			CssVariant::Css,
			hints.print_width,
			hints.attr,
		),
		"scss" => crate::oxc::format_embedded_style(
			code,
			CssVariant::Scss,
			hints.print_width,
			hints.attr,
		),
		"less" => crate::oxc::format_embedded_style(
			code,
			CssVariant::Less,
			hints.print_width,
			hints.attr,
		),
		"sass" => crate::sass::format_embedded_sass(code, hints.print_width),
		"graphql" | "gql" => crate::oxc::format_graphql(code, file_path),
		// Unknown embedded `lang` (e.g. stylus, coffee, jinja expr/stmt):
		// leave unmodified rather than failing the whole file.
		_ => return Ok(Cow::Borrowed(code)),
	};

	formatted.map(Cow::Owned).map_err(anyhow::Error::msg)
}

pub fn format_markup(source: &str, path: &Path) -> Result<String, String> {
	let lang = language_for_path(path)?;
	let file_path = path.to_str().unwrap_or("");
	format_text(source, lang, options(), |code, hints| {
		format_embedded_code(code, hints, file_path)
	})
	.map_err(|e| format!("Markup formatting error: {e}"))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn assert_idempotent(path: &str, input: &str) -> String {
		let once = format_markup(input, Path::new(path))
			.unwrap_or_else(|e| panic!("first pass failed for {path}: {e}"));
		let twice = format_markup(&once, Path::new(path))
			.unwrap_or_else(|e| panic!("second pass failed for {path}: {e}\nfirst pass:\n{once}"));
		assert_eq!(once, twice, "{path} is not idempotent");
		once
	}

	#[test]
	fn test_format_jinja_mustache_vento() {
		let cases = [
			(
				"page.jinja2",
				"<div>{%if ok%}<p>{{name}}</p>{%endif%}</div>",
				"{% if ok %}",
			),
			(
				"page_with_script.jinja2",
				"<script>const x = {{ val }};</script><p>{{name}}</p>",
				"const x = {{ val }};",
			),
			(
				"card.hbs",
				"<div>{{#if show}}<span>{{title}}</span>{{/if}}</div>",
				"{{#if show}}",
			),
			(
				"view.vto",
				"<div>{{if ok}}<p>{{title}}</p>{{/if}}</div>",
				"{{ if ok }}",
			),
		];
		for (name, input, expected) in cases {
			let once = assert_idempotent(name, input);
			assert!(once.contains(expected), "{name}: {once}");
		}
	}

	#[test]
	fn test_format_astro_full_component() {
		let input = r#"---
import Card from '../components/Card.astro'
import { getCollection } from 'astro:content'

interface Props {
  title: string
  items: string[]
}

const { title, items } = Astro.props
const posts = await getCollection('blog')
---
<main class="container" style="color:red;  font-family: 'Inter'">
<h1>{title}</h1>
{/* render list */}
<ul>
{items.map((item)=><li>{item}</li>)}
</ul>
<Card {...{ title, count: posts.length }} />
<button onclick="return false;">Click</button>
</main>
<script>
const count:number=1+2
console.log('count',count)
</script>
<script type="application/ld+json">
{"@context":"https://schema.org","@type":"WebSite"}
</script>
<style>
.container{display:flex;color:red}
:global(body){margin:0}
</style>
<style lang="scss">
.card { .title { font-weight: bold; } }
</style>
"#;

		let out = assert_idempotent("Page.astro", input);
		// Frontmatter formatted with Oxc + CONFIG (tabs, double quotes, semicolons, sorted imports)
		let astro_import = out.find("from \"astro:content\";").expect(&out);
		let rel_import = out.find("from \"../components/Card.astro\";").expect(&out);
		assert!(astro_import < rel_import, "imports should be sorted:\n{out}");
		assert!(out.contains("\ttitle: string;"), "tabs in frontmatter:\n{out}");
		assert!(
			out.contains("const posts = await getCollection(\"blog\");"),
			"top-level await + double quotes:\n{out}"
		);
		// Template JSX expression + comment + spread + inline style attr
		assert!(out.contains("{/* render list */}"), "{out}");
		assert!(out.contains("items.map((item) =>"), "{out}");
		assert!(
			out.contains("style=\"color: red; font-family: 'Inter'\""),
			"inline style formatted single-line with single inner quotes:\n{out}"
		);
		// Embedded <script> formatted as TypeScript
		assert!(out.contains("const count: number = 1 + 2;"), "{out}");
		assert!(out.contains("console.log(\"count\", count);"), "{out}");
		// Embedded JSON-LD formatted
		assert!(out.contains("\"@context\": \"https://schema.org\""), "{out}");
		// Embedded CSS & SCSS formatted with tabs
		assert!(out.contains("\tdisplay: flex;"), "{out}");
		assert!(out.contains("\t\tfont-weight: bold;"), "{out}");
	}

	#[test]
	fn test_format_astro_frontmatter_top_level_return() {
		let input = r#"---
import { getSession } from '../lib/auth'

const session = await getSession(Astro.request)
if (!session) {
  return Astro.redirect('/login')
}
if (session.expired) return new Response(null, { status: 401 })

const { user } = session
---
<main>
  <h1>Welcome, {user.name}</h1>
</main>
"#;
		let out = assert_idempotent("Guard.astro", input);
		assert!(
			out.contains("return Astro.redirect(\"/login\");"),
			"top-level return inside block:\n{out}"
		);
		assert!(
			out.contains("return new Response(null, { status: 401 });"),
			"top-level return statement:\n{out}"
		);
		assert!(out.contains("<h1>Welcome, {user.name}</h1>"), "{out}");

		// Bare top-level return directly in frontmatter
		let bare = "---\nreturn Astro.redirect('/home')\n---\n<div>unreachable</div>\n";
		let out_bare = assert_idempotent("Redirect.astro", bare);
		assert!(
			out_bare.contains("return Astro.redirect(\"/home\");"),
			"bare top-level return:\n{out_bare}"
		);
	}

	#[test]
	fn test_format_astro_empty_and_comment_frontmatter() {
		let empty = "---\n---\n<div>Hi</div>\n";
		let out = assert_idempotent("Empty.astro", empty);
		assert!(out.contains("---"), "{out}");
		assert!(out.contains("<div>Hi</div>"), "{out}");

		let comment_only = "---\n// frontmatter comment\n---\n<p>ok</p>\n";
		let out2 = assert_idempotent("Comment.astro", comment_only);
		assert!(out2.contains("// frontmatter comment"), "{out2}");
	}

	#[test]
	fn test_format_astro_style_variants_and_unknown_lang() {
		let input = r#"---
const x = 1
---
<div class="box">Hello</div>
<style lang="less">
@color: #fff;
.box{color:@color}
</style>
<style lang="sass">
.box
  color: red
</style>
<script lang="coffee">
square = (x) -> x * x
</script>
<style lang="stylus">
.box
  color red
</style>
"#;
		let out = assert_idempotent("Variants.astro", input);
		assert!(out.contains("const x = 1;"), "{out}");
		assert!(out.contains("color: @color;"), "{out}");
		assert!(out.contains("square = (x) -> x * x"), "{out}");
		assert!(out.contains("color red"), "{out}");
	}

	#[test]
	fn test_format_vue_sfc() {
		let input = r#"<template>
<div class="wrapper" style="color:red;padding:4px">
<button @click="greet('world')" :class="{active:status==='ok'}">{{ok?'yes':'no'}}</button>
<ul>
<li v-for="(item, idx) in items" :key="item.id">{{item.name}}</li>
</ul>
</div>
</template>
<script setup lang="ts" generic="T extends string,U">
import Child from './Child.vue'
import { ref } from 'vue'

const props = defineProps<{ items: Array<{ id: number; name: T }> }>()
const status = ref<'ok' | 'err'>('ok')
function greet(who:string){console.log(who,props.items.length)}
</script>
<style scoped lang="scss">
.wrapper {
  :deep(.inner) { color: v-bind(color); }
}
</style>
"#;

		let out = assert_idempotent("App.vue", input);
		// Attributes keep double quotes with single quotes inside JS expressions
		assert!(out.contains("@click=\"greet('world')\""), "{out}");
		assert!(
			out.contains(":class=\"{ active: status === 'ok' }\""),
			"{out}"
		);
		// Interpolation uses Fama double quotes
		assert!(out.contains("{{ ok ? \"yes\" : \"no\" }}"), "{out}");
		// Inline style formatted single-line
		assert!(out.contains("style=\"color: red; padding: 4px\""), "{out}");
		// TypeScript generic attribute formatted
		assert!(out.contains("generic=\"T extends string, U\""), "{out}");
		// Script imports sorted and formatted with tabs + double quotes + semicolons
		let vue_import = out.find("from \"vue\";").expect(&out);
		let rel_import = out.find("from \"./Child.vue\";").expect(&out);
		assert!(vue_import < rel_import, "imports should be sorted:\n{out}");
		assert!(out.contains("const status = ref<\"ok\" | \"err\">(\"ok\");"), "{out}");
		// SCSS formatted with tabs and preserving :deep + v-bind
		assert!(out.contains(":deep(.inner)"), "{out}");
		assert!(out.contains("color: v-bind(color);"), "{out}");
	}

	#[test]
	fn test_format_svelte_component() {
		let input = r#"<script module lang="ts">
export const VERSION:string='1.0'
</script>
<script lang="ts">
import Counter from './Counter.svelte'
import { onMount } from 'svelte'

let count = $state(0)
let doubled = $derived(count*2)
const items = [{id:1,name:'a'}]
onMount(()=>{console.log('mounted')})
</script>
{#if count>0}
<p style="color:blue;margin:0">{doubled}</p>
{:else}
<ul>
{#each items as {id,name} (id)}
<li>{name}</li>
{/each}
</ul>
{/if}
<Counter {count} />
<style>
p{color:blue}
:global(.active){font-weight:bold}
</style>
"#;

		let out = assert_idempotent("App.svelte", input);
		assert!(out.contains("export const VERSION: string = \"1.0\";"), "{out}");
		let svelte_import = out.find("from \"svelte\";").expect(&out);
		let rel_import = out.find("from \"./Counter.svelte\";").expect(&out);
		assert!(svelte_import < rel_import, "imports should be sorted:\n{out}");
		assert!(out.contains("let doubled = $derived(count * 2);"), "{out}");
		assert!(out.contains("{#if count > 0}"), "{out}");
		assert!(out.contains("style=\"color: blue; margin: 0\""), "{out}");
		assert!(out.contains("{#each items as { id, name } (id)}"), "{out}");
		assert!(out.contains("\tcolor: blue;"), "{out}");
		assert!(out.contains(":global(.active)"), "{out}");
	}

	#[test]
	fn test_format_markup_syntax_error() {
		let invalid_cases = [
			("bad.j2", "<div><span></div>"),
			// Astro markup, expression & frontmatter errors
			("unclosed_expr.astro", "<div>{title</div>"),
			("bad_fm_ts.astro", "---\nconst x = ;\n---\n<div>hi</div>"),
			("bad_script.astro", "<script>function (</script>"),
			("bad_style.astro", "<style>div { color: </style>"),
			("bad_html.astro", "<div><span></div>"),
			// Vue errors
			("bad_tpl.vue", "<template><div><span></div></template>"),
			("bad_script.vue", "<script lang=\"ts\">const x: = 1;</script>"),
			("bad_style.vue", "<style lang=\"scss\">.a { color: </style>"),
			// Svelte errors
			("bad_block.svelte", "{#if ok}<p>hi</p>"),
			("bad_script.svelte", "<script lang=\"ts\">let x = ;</script>"),
			("bad_style.svelte", "<style>p { color: </style>"),
		];
		for (name, input) in invalid_cases {
			let res = format_markup(input, Path::new(name));
			assert!(
				res.is_err(),
				"expected syntax error for {name}, got Ok({:?})",
				res.ok()
			);
		}
	}
}

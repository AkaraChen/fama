//! Indented Sass (`.sass`) formatter via `malva`.
//!
//! `oxc_formatter_css` supports CSS, SCSS, and Less, but not indented `.sass`
//! syntax; `malva` is retained solely for `.sass` files and `<style lang="sass">`.

use fama_common::{Formatter, IndentStyle, LineEnding, QuoteStyle, TrailingComma, CONFIG};
use std::path::Path;
use std::sync::OnceLock;

/// Formatter implementation for indented Sass (`.sass`) via `malva`.
pub struct SassFormatter;

impl Formatter for SassFormatter {
	fn name(&self) -> &'static str {
		"sass"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["sass"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_sass(content, path.to_str().unwrap_or(""))
	}
}

fn malva_options() -> &'static malva::config::FormatOptions {
	use malva::config::{FormatOptions, LanguageOptions, LayoutOptions, LineBreak, Quotes};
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
				QuoteStyle::Single => Quotes::AlwaysSingle,
				QuoteStyle::Double => Quotes::AlwaysDouble,
			},
			trailing_comma: matches!(CONFIG.trailing_comma, TrailingComma::All),
			..Default::default()
		},
	})
}

pub fn format_sass(source: &str, _file_path: &str) -> Result<String, String> {
	malva::format_text(source, malva::Syntax::Sass, malva_options())
		.map_err(|e| format!("SASS formatting error: {e}"))
}

pub(crate) fn format_embedded_sass(
	source: &str,
	print_width: usize,
) -> Result<String, String> {
	let mut options = malva_options().clone();
	options.layout.print_width = if print_width == 0 {
		CONFIG.line_width as usize
	} else {
		print_width
	};
	malva::format_text(source, malva::Syntax::Sass, &options)
		.map_err(|e| format!("SASS formatting error: {e}"))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_format_sass() {
		let source = ".foo\n  margin: 0";
		let result = format_sass(source, "test.sass").unwrap();
		assert!(result.contains("margin"));
	}
}

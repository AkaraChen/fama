// toml-fmt - TOML formatting module using oxc_formatter_toml

use fama_common::{Formatter, IndentStyle, LineEnding, TrailingComma, CONFIG};
use oxc_allocator::Allocator;
use oxc_formatter_core::{
	IndentStyle as OxcIndentStyle, IndentWidth, LineEnding as OxcLineEnding,
	LineWidth,
};
use oxc_formatter_toml::{TomlFormatOptions, TrailingCommas};
use std::cell::RefCell;
use std::path::Path;

const MAX_RETAINED_ALLOCATOR_BYTES: usize = 16 * 1024 * 1024;

thread_local! {
	static TOML_ALLOCATOR: RefCell<Allocator> = RefCell::new(Allocator::new());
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

fn with_allocator<R>(f: impl FnOnce(&Allocator) -> R) -> R {
	TOML_ALLOCATOR.with(|cell| {
		if let Ok(mut guard) = cell.try_borrow_mut() {
			let reset_guard = ResetGuard(&mut guard);
			f(reset_guard.0)
		} else {
			let allocator = Allocator::new();
			f(&allocator)
		}
	})
}

/// Formatter implementation for TOML via `oxc_formatter_toml`.
pub struct TomlFormatter;

impl Formatter for TomlFormatter {
	fn name(&self) -> &'static str {
		"toml"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["toml"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_toml(content, path.to_str().unwrap_or(""))
	}
}

fn toml_options() -> TomlFormatOptions {
	TomlFormatOptions {
		indent_style: match CONFIG.indent_style {
			IndentStyle::Tabs => OxcIndentStyle::Tab,
			IndentStyle::Spaces => OxcIndentStyle::Space,
		},
		indent_width: IndentWidth::try_from(CONFIG.indent_width)
			.unwrap_or_default(),
		line_width: LineWidth::try_from(CONFIG.line_width).unwrap_or_default(),
		line_ending: match CONFIG.line_ending {
			LineEnding::Lf => OxcLineEnding::Lf,
			LineEnding::Crlf => OxcLineEnding::Crlf,
		},
		trailing_commas: match CONFIG.trailing_comma {
			TrailingComma::All => TrailingCommas::Always,
			TrailingComma::None => TrailingCommas::Never,
		},
	}
}

/// Format TOML source code using `oxc_formatter_toml`.
pub fn format_toml(source: &str, _file_path: &str) -> Result<String, String> {
	if source.trim().is_empty() {
		return Ok(String::new());
	}

	let options = toml_options();
	with_allocator(|allocator| {
		let formatted = oxc_formatter_toml::format(allocator, source, options)
			.map_err(|e| format!("TOML parse error: {e}"))?;
		formatted
			.print()
			.map(|p| p.into_code())
			.map_err(|e| format!("TOML print error: {e}"))
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_format_toml() {
		let source = "[package]\nname=\"test\"\nversion=\"1.0.0\"";
		let result = format_toml(source, "test.toml").unwrap();
		assert!(result.contains("[package]"));
		assert!(result.contains("name = \"test\""));
		assert!(result.contains("version = \"1.0.0\""));
	}

	#[test]
	fn test_format_toml_with_array() {
		let source =
			"[dependencies]\nserde = {version=\"1.0\",features=[\"derive\"]}";
		let result = format_toml(source, "Cargo.toml").unwrap();
		assert!(result.contains("[dependencies]"));
		assert!(result.contains("serde"));
		let twice = format_toml(&result, "Cargo.toml").unwrap();
		assert_eq!(result, twice);
	}

	#[test]
	fn test_format_toml_trailing_newline() {
		let source = "[package]\nname = \"test\"";
		let result = format_toml(source, "test.toml").unwrap();
		assert!(result.ends_with('\n'));
	}

	#[test]
	fn test_format_toml_invalid_syntax() {
		let source = "[package\nname = ";
		let result = format_toml(source, "test.toml");
		assert!(result.is_err());
	}
}

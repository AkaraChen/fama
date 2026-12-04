//! JSON5 formatter via `oxc_formatter_json`.

use fama_common::Formatter;
use std::path::Path;

/// Formatter implementation for JSON5 via `oxc_formatter_json`.
pub struct Json5Formatter;

impl Formatter for Json5Formatter {
	fn name(&self) -> &'static str {
		"json5"
	}

	fn extensions(&self) -> &'static [&'static str] {
		&["json5"]
	}

	fn format(&self, content: &str, path: &Path) -> Result<String, String> {
		format_json5(content, path)
	}
}

pub fn format_json5(source: &str, path: &Path) -> Result<String, String> {
	crate::oxc::format_json5(source, path.to_str().unwrap_or("config.json5"))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn test_format_json5_and_idempotence() {
		let messy = "{\n  // comment\n  unquotedKey: 'single',\n  hex: 0x10,\n  arr: [1,2,],\n}\n";
		let once = format_json5(messy, Path::new("cfg.json5")).unwrap();
		assert!(once.contains("unquotedKey: \"single\""), "{once}");
		assert!(once.contains("\t// comment"), "{once}");
		let twice = format_json5(&once, Path::new("cfg.json5")).unwrap();
		assert_eq!(once, twice);
	}

	#[test]
	fn test_format_json5_invalid() {
		assert!(format_json5("{ broken: ", Path::new("bad.json5")).is_err());
	}
}

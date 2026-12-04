//! Web, markup, style, data, and document-container formatters.

pub mod json5;
pub mod jupyter;
pub mod markup;
pub mod mdx;
pub mod oxc;
pub mod sass;

use fama_common::Formatter;

/// All web and document formatters registered by `fama`.
pub const FORMATTERS: &[&dyn Formatter] = &[
	&oxc::OxcFormatter,
	&sass::SassFormatter,
	&json5::Json5Formatter,
	&jupyter::JupyterFormatter,
	&markup::MarkupFormatter,
	&mdx::MdxFormatter,
];

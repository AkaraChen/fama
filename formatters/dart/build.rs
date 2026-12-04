use std::env;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

fn main() {
	println!("cargo:rustc-check-cfg=cfg(dartc_native)");

	let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
	let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
	let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

	let native_label = match (
		target_os.as_str(),
		target_env.as_str(),
		target_arch.as_str(),
	) {
		("linux", "gnu", "x86_64") => Some("linux_x64"),
		("linux", "gnu", "aarch64") => Some("linux_arm64"),
		("macos", _, "aarch64") => Some("macos_arm64"),
		_ => None,
	};

	if let Some(label) = native_label {
		println!("cargo:rustc-cfg=dartc_native");
		link_native_dartc(label, &target_os);
	} else {
		emit_wasm_hash();
	}
}

fn link_native_dartc(label: &str, target_os: &str) {
	let archive_zst = PathBuf::from(format!("native/libdartfmt-{label}.a.zst"));
	println!("cargo:rerun-if-changed={}", archive_zst.display());

	let out_dir = PathBuf::from(
		env::var("OUT_DIR").expect("OUT_DIR not set by Cargo"),
	);
	let out_archive = out_dir.join("libdartfmt.a");

	let src_file = File::open(&archive_zst).unwrap_or_else(|e| {
		panic!(
			"failed to open vendored dartc archive {}: {e}",
			archive_zst.display()
		)
	});
	let mut decoder = ruzstd::StreamingDecoder::new(BufReader::new(src_file))
		.unwrap_or_else(|e| {
			panic!(
				"failed to initialize zstd decoder for {}: {e}",
				archive_zst.display()
			)
		});
	let dst_file = File::create(&out_archive).unwrap_or_else(|e| {
		panic!(
			"failed to create decompressed archive {}: {e}",
			out_archive.display()
		)
	});
	let mut writer = BufWriter::new(dst_file);
	io::copy(&mut decoder, &mut writer).unwrap_or_else(|e| {
		panic!(
			"failed to decompress {} into {}: {e}",
			archive_zst.display(),
			out_archive.display()
		)
	});

	println!("cargo:rustc-link-search=native={}", out_dir.display());
	println!("cargo:rustc-link-lib=static=dartfmt");

	match target_os {
		"linux" => {
			println!("cargo:rustc-link-lib=m");
			println!("cargo:rustc-link-lib=pthread");
			println!("cargo:rustc-link-lib=dl");
		}
		"macos" => {
			println!("cargo:rustc-link-lib=System");
		}
		_ => {}
	}
}

fn emit_wasm_hash() {
	let wasm_path = Path::new("wasm/dart_fmt.wasm.zst");
	println!("cargo:rerun-if-changed={}", wasm_path.display());

	let bytes = fs::read(wasm_path)
		.expect("failed to read formatters/dart/wasm/dart_fmt.wasm.zst");
	let digest = Sha256::digest(&bytes);
	let hash: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
	println!("cargo:rustc-env=DART_FMT_WASM_HASH={hash}");
}

//! Compiles MuPDF (PDF core only), the bundled libraries it needs and the C shim.
//!
//! The file lists of the bundled libraries come from MuPDF's own `Makelists`, so updating MuPDF
//! normally needs no changes here. Flags mirror `Makelists` and `platform/win32/*.vcxproj`.

use std::path::{Path, PathBuf};
use std::{env, fs};

mod patches;

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.parent().unwrap().parent().unwrap();
    let mupdf = root.join("third_party").join("mupdf");
    let makelists = mupdf.join("Makelists");

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=patches.rs");
    println!("cargo:rerun-if-changed=shim");
    println!("cargo:rerun-if-changed={}", mupdf.join(".kokodoc-version").display());

    let Ok(lists) = fs::read_to_string(&makelists) else {
        panic!(
            "MuPDF sources are missing ({}). Run: powershell -ExecutionPolicy Bypass -File scripts\\fetch-mupdf.ps1",
            makelists.display()
        );
    };
    println!("cargo:rustc-env=KOKODOC_MUPDF_SRC={}", mupdf.display());

    let lib = |name: &str| Library { root: &mupdf, lists: &lists, name: name.to_owned() };

    // Order matters only for readability: every group becomes its own static library.
    lib("FREETYPE")
        .build()
        .include(mupdf.join("thirdparty/freetype/include"))
        .include(mupdf.join("scripts/freetype"))
        .define("FT2_BUILD_LIBRARY", None)
        .define("FT_CONFIG_MODULES_H", "\"slimftmodules.h\"")
        .define("FT_CONFIG_OPTIONS_H", "\"slimftoptions.h\"")
        .compile("kk_freetype");
    lib("LCMS2")
        .build()
        .include(mupdf.join("thirdparty/lcms2/include"))
        .define("HAVE_LCMS2MT", "1")
        .define("LCMS2MT_PREFIX", "lcms2mt_")
        .compile("kk_lcms2");
    lib("LIBJPEG")
        .build()
        .include(mupdf.join("scripts/libjpeg"))
        .include(mupdf.join("thirdparty/libjpeg"))
        .compile("kk_libjpeg");
    lib("ZLIB").build().include(mupdf.join("thirdparty/zlib")).compile("kk_zlib");
    lib("JBIG2DEC")
        .build()
        .include(mupdf.join("include"))
        .include(mupdf.join("thirdparty/jbig2dec"))
        .define("HAVE_STDINT_H", None)
        .define("JBIG_EXTERNAL_MEMENTO_H", "\"mupdf/memento.h\"")
        .compile("kk_jbig2dec");
    lib("OPENJPEG")
        .build()
        .include(mupdf.join("thirdparty/openjpeg/src/lib/openjp2"))
        .define("OPJ_STATIC", None)
        .define("OPJ_HAVE_INTTYPES_H", None)
        .define("OPJ_HAVE_STDINT_H", None)
        .define("MUTEX_win32", None) // decoding in several threads
        .compile("kk_openjpeg");
    lib("BROTLI").build().include(mupdf.join("thirdparty/brotli/c/include")).compile("kk_brotli");
    lib("MUJS").build().include(mupdf.join("thirdparty/mujs")).compile("kk_mujs");

    // Corrected copies of some files; headers among them have to be found before the originals.
    let patched = PathBuf::from(env::var("OUT_DIR").unwrap()).join("patched");
    let copies: Vec<(PathBuf, PathBuf)> =
        patches::PATCHES.iter().map(|p| (mupdf.join(p.file), p.apply(&mupdf, &patched))).collect();

    // MuPDF itself: the generic layer ("fitz") and the PDF layer, without other document formats.
    let mut core = base_build();
    core.include(patched.join("include"));
    core_settings(&mut core, &mupdf);
    for dir in ["source/fitz", "source/pdf"] {
        let mut files: Vec<PathBuf> = fs::read_dir(mupdf.join(dir))
            .unwrap_or_else(|e| panic!("cannot list {dir}: {e}"))
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "c"))
            .filter(|p| !SKIPPED.contains(&p.file_name().unwrap().to_str().unwrap()))
            .collect();
        files.sort();
        let same = |a: &Path, b: &Path| a.components().eq(b.components());
        core.files(files.iter().map(|f| copies.iter().find(|(from, _)| same(from, f)).map_or(f, |(_, to)| to)));
        // Corrected copies include private headers from the original folder.
        core.include(mupdf.join(dir));
    }
    core.compile("kk_mupdf");

    let mut shim = base_build();
    shim.include(patched.join("include"));
    core_settings(&mut shim, &mupdf);
    shim.include(manifest.join("shim"));
    for file in [
        "kk_core.c",
        "kk_save.c",
        "kk_render.c",
        "kk_objects.c",
        "kk_fonts.c",
        "kk_pages.c",
        "kk_graft.c",
        "kk_drawing.c",
    ] {
        shim.file(manifest.join("shim").join(file));
    }
    shim.compile("kk_shim");

    // CryptGenRandom, used for file identifiers and encryption keys.
    println!("cargo:rustc-link-lib=advapi32");
}

/// Files of MuPDF's generic layer that belong to disabled features and need extra libraries.
const SKIPPED: &[&str] = &[
    "harfbuzz.c",       // only used by the HTML layout engine
    "leptonica-wrap.c", // OCR
    "output-docx.c",    // needs the "extract" library
];

struct Library<'a> {
    root: &'a Path,
    lists: &'a str,
    name: String,
}

impl Library<'_> {
    fn build(&self) -> cc::Build {
        let prefix = format!("{}_SRC", self.name);
        let mut build = base_build();
        let mut count = 0;
        for line in self.lists.lines() {
            let Some(rest) = line.strip_prefix(&prefix) else { continue };
            let Some((_, path)) = rest.split_once('=') else { continue };
            build.file(self.root.join(path.trim()));
            count += 1;
        }
        assert!(count > 0, "no {prefix} entries in Makelists: the MuPDF layout has changed");
        build
    }
}

/// Settings shared by all C code. Always optimised, also in debug builds of the Rust code.
fn base_build() -> cc::Build {
    let mut build = cc::Build::new();
    build
        .opt_level(2)
        .debug(false)
        .warnings(false)
        .define("NDEBUG", None)
        .define("WIN64", None)
        .define("_CRT_SECURE_NO_WARNINGS", None)
        .flag_if_supported("/w")
        .flag_if_supported("/utf-8")
        .flag_if_supported("/Gw") // lets the linker drop unused global data
        .flag_if_supported("/Gy"); // lets the linker drop unused functions
    build
}

fn core_settings(build: &mut cc::Build, mupdf: &Path) {
    for dir in [
        "include",
        "scripts/freetype",
        "scripts/libjpeg",
        "thirdparty/freetype/include",
        "thirdparty/lcms2/include",
        "thirdparty/libjpeg",
        "thirdparty/zlib",
        "thirdparty/jbig2dec",
        "thirdparty/openjpeg/src/lib/openjp2",
        "thirdparty/brotli/c/include",
        "thirdparty/mujs",
    ] {
        build.include(mupdf.join(dir));
    }
    build
        .define("HAVE_LCMS2MT", "1")
        .define("LCMS2MT_PREFIX", "lcms2mt_")
        .define("OPJ_STATIC", None)
        .define("OPJ_HAVE_INTTYPES_H", None)
        .define("OPJ_HAVE_STDINT_H", None)
        // Fixed 8-bit antialiasing lets the compiler simplify the rasteriser.
        .define("AA_BITS", "8");
    // Only PDF is needed: no other input formats, no HTML engine, no office output, no barcodes.
    for feature in [
        "FZ_ENABLE_XPS",
        "FZ_ENABLE_SVG",
        "FZ_ENABLE_CBZ",
        "FZ_ENABLE_IMG",
        "FZ_ENABLE_HTML",
        "FZ_ENABLE_MD",
        "FZ_ENABLE_EPUB",
        "FZ_ENABLE_FB2",
        "FZ_ENABLE_MOBI",
        "FZ_ENABLE_TXT",
        "FZ_ENABLE_OFFICE",
        "FZ_ENABLE_HTML_ENGINE",
        "FZ_ENABLE_OCR_OUTPUT",
        "FZ_ENABLE_DOCX_OUTPUT",
        "FZ_ENABLE_ODT_OUTPUT",
        "FZ_ENABLE_BARCODE",
        "FZ_ENABLE_HYPHEN",
    ] {
        build.define(feature, "0");
    }
    // Keep only the 14 standard PDF fonts; everything else comes from Windows (src/sysfont.rs).
    for font_set in ["TOFU", "TOFU_CJK", "TOFU_SIL", "TOFU_NOTO", "TOFU_SYMBOL", "TOFU_EMOJI"] {
        build.define(font_set, None);
    }
}

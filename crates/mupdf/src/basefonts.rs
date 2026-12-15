//! The 14 standard PDF fonts, linked into the program for MuPDF's `noto.c`.
//!
//! MuPDF's Visual Studio build does this with a separate tool because MSVC limits string literals;
//! exporting the symbols from Rust needs no extra build step.

macro_rules! embed {
    ($data:ident, $size:ident, $file:literal) => {
        #[allow(non_upper_case_globals)]
        #[unsafe(no_mangle)]
        pub static $data: [u8; include_bytes!(concat!(env!("KOKODOC_MUPDF_SRC"), "/resources/fonts/urw/", $file))
            .len()] = *include_bytes!(concat!(env!("KOKODOC_MUPDF_SRC"), "/resources/fonts/urw/", $file));
        #[allow(non_upper_case_globals)]
        #[unsafe(no_mangle)]
        pub static $size: u32 = $data.len() as u32;
    };
}

embed!(_binary_Dingbats_cff, _binary_Dingbats_cff_size, "Dingbats.cff");
embed!(_binary_NimbusBoxes_Regular_cff, _binary_NimbusBoxes_Regular_cff_size, "NimbusBoxes-Regular.cff");
embed!(_binary_NimbusMonoPS_Bold_cff, _binary_NimbusMonoPS_Bold_cff_size, "NimbusMonoPS-Bold.cff");
embed!(_binary_NimbusMonoPS_BoldItalic_cff, _binary_NimbusMonoPS_BoldItalic_cff_size, "NimbusMonoPS-BoldItalic.cff");
embed!(_binary_NimbusMonoPS_Italic_cff, _binary_NimbusMonoPS_Italic_cff_size, "NimbusMonoPS-Italic.cff");
embed!(_binary_NimbusMonoPS_Regular_cff, _binary_NimbusMonoPS_Regular_cff_size, "NimbusMonoPS-Regular.cff");
embed!(_binary_NimbusRoman_Bold_cff, _binary_NimbusRoman_Bold_cff_size, "NimbusRoman-Bold.cff");
embed!(_binary_NimbusRoman_BoldItalic_cff, _binary_NimbusRoman_BoldItalic_cff_size, "NimbusRoman-BoldItalic.cff");
embed!(_binary_NimbusRoman_Italic_cff, _binary_NimbusRoman_Italic_cff_size, "NimbusRoman-Italic.cff");
embed!(_binary_NimbusRoman_Regular_cff, _binary_NimbusRoman_Regular_cff_size, "NimbusRoman-Regular.cff");
embed!(_binary_NimbusSans_Bold_cff, _binary_NimbusSans_Bold_cff_size, "NimbusSans-Bold.cff");
embed!(_binary_NimbusSans_BoldItalic_cff, _binary_NimbusSans_BoldItalic_cff_size, "NimbusSans-BoldItalic.cff");
embed!(_binary_NimbusSans_Italic_cff, _binary_NimbusSans_Italic_cff_size, "NimbusSans-Italic.cff");
embed!(_binary_NimbusSans_Regular_cff, _binary_NimbusSans_Regular_cff_size, "NimbusSans-Regular.cff");
embed!(_binary_StandardSymbolsPS_cff, _binary_StandardSymbolsPS_cff_size, "StandardSymbolsPS.cff");

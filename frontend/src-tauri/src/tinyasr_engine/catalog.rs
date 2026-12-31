// tinyasr_engine/catalog.rs
//
// TinyASR language packs, pinned to one upstream commit. Sizes and SHA-256 were taken from
// https://github.com/dkaraush/tinyasr/tree/<UPSTREAM_COMMIT>/models

pub const UPSTREAM_COMMIT: &str = "c2e03f26442ab2e4b9e14c3919a85eede2f86d84";

/// A downloadable file: `<file>.gz` upstream, stored uncompressed as `<file>`.
pub struct ModelFile {
    pub file: &'static str,
    pub gz_size: u64,
    pub size: u64,
    pub gz_sha256: &'static str,
}

impl ModelFile {
    pub fn url(&self) -> String {
        format!(
            "https://raw.githubusercontent.com/dkaraush/tinyasr/{}/models/{}.gz",
            UPSTREAM_COMMIT, self.file
        )
    }
}

pub struct Pack {
    pub name: &'static str,
    pub languages: &'static str,
    pub file: ModelFile,
}

/// Voice activity detection, needed by every pack.
pub const VAD: ModelFile = ModelFile {
    file: "silero_vad.onnx",
    gz_size: 1936861,
    size: 2204103,
    gz_sha256: "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
};

/// Spoken language identification, used when the language is set to auto-detect.
pub const LID: ModelFile = ModelFile {
    file: "tinylid.bin",
    gz_size: 3878012,
    size: 4443098,
    gz_sha256: "3c5a84e8ef21c8245f07a9fe1f3ea2c0bf1366b2a2db7ecc26668d491ecf8e79",
};

pub const PACKS: &[Pack] = &[
    Pack {
        name: "en-es-it-pt",
        languages: "English, Spanish, Italian, Portuguese",
        file: ModelFile {
            file: "en-es-it-pt.tzf",
            gz_size: 32201841,
            size: 36923569,
            gz_sha256: "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
        },
    },
    Pack {
        name: "hi-mr-ur",
        languages: "Hindi, Marathi, Urdu",
        file: ModelFile {
            file: "hi-mr-ur.tzf",
            gz_size: 31845599,
            size: 42916681,
            gz_sha256: "5f537351717b1770462a9d5b5c073e02a8f861b7610afcf517f7b7127cff3840",
        },
    },
    Pack {
        name: "fr-de",
        languages: "French, German",
        file: ModelFile {
            file: "fr-de.tzf",
            gz_size: 32274593,
            size: 37013290,
            gz_sha256: "bad824503ae2250abab9004e36e863746e540209e01200a2294314e185a6b226",
        },
    },
    Pack {
        name: "en-ru-uk",
        languages: "English, Russian, Ukrainian",
        file: ModelFile {
            file: "en-ru-uk.tzf",
            gz_size: 33400935,
            size: 38257705,
            gz_sha256: "5215d4e6c90b9c119f1267862d83833ba5b6ea9c28c5df4ebefe4265e26f2f53",
        },
    },
    Pack {
        name: "en-fa",
        languages: "English, Persian",
        file: ModelFile {
            file: "en-fa.tzf",
            gz_size: 30111631,
            size: 34619127,
            gz_sha256: "026ec5da9f9eede7619f2c18e1fe2766a389dd6368f998572d2edc7cb9e36411",
        },
    },
    Pack {
        name: "en-km",
        languages: "English, Khmer",
        file: ModelFile {
            file: "en-km.tzf",
            gz_size: 30127841,
            size: 34618350,
            gz_sha256: "3c967ecf85208ef859f8610084df306b844f01a82f072aeda1413f960774d590",
        },
    },
    Pack {
        name: "am",
        languages: "Amharic",
        file: ModelFile {
            file: "am.tzf",
            gz_size: 36730123,
            size: 41182851,
            gz_sha256: "51a75b6df8bdc1b1d220015c5a9849499dfe63b8e1c59b7e9d4fa5777f6bb827",
        },
    },
    Pack {
        name: "ar",
        languages: "Arabic",
        file: ModelFile {
            file: "ar.tzf",
            gz_size: 31288207,
            size: 47732701,
            gz_sha256: "5fe1ead077de58c3ad899b9ca8f25bf64797872ca8f8a380d41a8ed927e8cbb4",
        },
    },
    Pack {
        name: "be",
        languages: "Belarusian",
        file: ModelFile {
            file: "be.tzf",
            gz_size: 36771925,
            size: 41182431,
            gz_sha256: "550c75a2e67f7d9a8f9a294a30d174ea3d4e6823035ce7905581f034c406f744",
        },
    },
    Pack {
        name: "bn",
        languages: "Bengali",
        file: ModelFile {
            file: "bn.tzf",
            gz_size: 35834382,
            size: 40115488,
            gz_sha256: "acf676cdf33b97072f83224a5af7af105f1a4d86d7e448b6a4afc5d387cba791",
        },
    },
    Pack {
        name: "bg-sr-hr-bs-sl-mk",
        languages: "Bulgarian, Serbian, Croatian, Bosnian, Slovenian, Macedonian",
        file: ModelFile {
            file: "bg-sr-hr-bs-sl-mk.tzf",
            gz_size: 36792926,
            size: 41178617,
            gz_sha256: "633afa5ce0d5f8395bf340c40d74135e8c688e9039d7a29b2f3793ceb1fe55a9",
        },
    },
    Pack {
        name: "my",
        languages: "Burmese",
        file: ModelFile {
            file: "my.tzf",
            gz_size: 35838550,
            size: 40117529,
            gz_sha256: "d0deec7b8c745e5f66424c3b98e745d300b0c5f881372a040216dfcbdffda7ce",
        },
    },
    Pack {
        name: "yue",
        languages: "Cantonese",
        file: ModelFile {
            file: "yue.tzf",
            gz_size: 39728127,
            size: 44359429,
            gz_sha256: "8e7cce5aed5c546930259bb7f0eb5073b72194c2a403775b5b30e00c32fec29e",
        },
    },
    Pack {
        name: "zh",
        languages: "Chinese",
        file: ModelFile {
            file: "zh.tzf",
            gz_size: 37248441,
            size: 49852403,
            gz_sha256: "5c381dab6ed388ac485c957835e3fe0d67edaebf00c98163b0666dabab478eea",
        },
    },
    Pack {
        name: "nl-sv-no-da-is-af",
        languages: "Dutch, Swedish, Norwegian, Danish, Icelandic, Afrikaans",
        file: ModelFile {
            file: "nl-sv-no-da-is-af.tzf",
            gz_size: 38278216,
            size: 42774575,
            gz_sha256: "f3953e13b986071c11fc333ae6d9ca973fc0a67e9364fb5203e4ac7082e8d234",
        },
    },
    Pack {
        name: "ka-hy",
        languages: "Georgian, Armenian",
        file: ModelFile {
            file: "ka-hy.tzf",
            gz_size: 36813389,
            size: 41183471,
            gz_sha256: "28977ea8f4dae34968e1bc8f717dc8c34773fdbad97e5991c4fa369e22e5d73b",
        },
    },
    Pack {
        name: "el",
        languages: "Greek",
        file: ModelFile {
            file: "el.tzf",
            gz_size: 35845004,
            size: 40113843,
            gz_sha256: "d3f8672c1908d2bcc34c92ee33b32ea89deea0c0e94559b923d5b4a7f3cc2361",
        },
    },
    Pack {
        name: "gu-bn-pa-si-or-as",
        languages: "Gujarati, Bengali, Punjabi, Sinhala, Odia, Assamese",
        file: ModelFile {
            file: "gu-bn-pa-si-or-as.tzf",
            gz_size: 38290793,
            size: 42788832,
            gz_sha256: "5199fb8981ed019731d7baa1b078043607814b9c10ee76f0ef741a4583d9c83d",
        },
    },
    Pack {
        name: "he",
        languages: "Hebrew",
        file: ModelFile {
            file: "he.tzf",
            gz_size: 37799563,
            size: 42249722,
            gz_sha256: "dcda824d137c690816796803af6dfccaab82beb3a1d9387e446803b12aa2d365",
        },
    },
    Pack {
        name: "hu-fi-et",
        languages: "Hungarian, Finnish, Estonian",
        file: ModelFile {
            file: "hu-fi-et.tzf",
            gz_size: 37774766,
            size: 42240304,
            gz_sha256: "1a9748a89206e1dd0d34111d36e9c26e6ce81118da9258287601adcaaebca353",
        },
    },
    Pack {
        name: "id-ms",
        languages: "Indonesian, Malay",
        file: ModelFile {
            file: "id-ms.tzf",
            gz_size: 31307751,
            size: 37020915,
            gz_sha256: "6182c427226c7ac59e92690fb86cde8414eba8ecb41af1d048bfb19d0e552756",
        },
    },
    Pack {
        name: "ja",
        languages: "Japanese",
        file: ModelFile {
            file: "ja.tzf",
            gz_size: 38764152,
            size: 43302166,
            gz_sha256: "a45ae9ceefd835f445129186d305162ee40a2c7603b2c8bd762e4a51cbb303d7",
        },
    },
    Pack {
        name: "kk-ky",
        languages: "Kazakh, Kyrgyz",
        file: ModelFile {
            file: "kk-ky.tzf",
            gz_size: 37766871,
            size: 42249763,
            gz_sha256: "8cebf29c2f128fbbeed46a93681f47303dc80d0418a723671ba56fe2c2da1f06",
        },
    },
    Pack {
        name: "ko",
        languages: "Korean",
        file: ModelFile {
            file: "ko.tzf",
            gz_size: 37771646,
            size: 42241406,
            gz_sha256: "90628502ceb88b0d06f7d47a0d01f2a2c5be7ff5df940050c8a58837396a24f0",
        },
    },
    Pack {
        name: "ku",
        languages: "Kurdish",
        file: ModelFile {
            file: "ku.tzf",
            gz_size: 36787172,
            size: 41178347,
            gz_sha256: "9036cad19914bbdef6e57e75632c397bfea8a38fa2c247ac07098deb73e4b04a",
        },
    },
    Pack {
        name: "lt-lv",
        languages: "Lithuanian, Latvian",
        file: ModelFile {
            file: "lt-lv.tzf",
            gz_size: 36807639,
            size: 41175992,
            gz_sha256: "908d833e27a77289c20ff114b9567e45836d33eb7b79af037df649906b7d6991",
        },
    },
    Pack {
        name: "mn",
        languages: "Mongolian",
        file: ModelFile {
            file: "mn.tzf",
            gz_size: 36715471,
            size: 41184009,
            gz_sha256: "4ad0c074a4996f2e7de27a96504b5967fb53dc218b1c701c7c7b34d87f50f295",
        },
    },
    Pack {
        name: "fa",
        languages: "Persian",
        file: ModelFile {
            file: "fa.tzf",
            gz_size: 35815700,
            size: 40114515,
            gz_sha256: "aaec798b1752cac92070a21f76ade1eb5773d118990345006f92891978a81514",
        },
    },
    Pack {
        name: "pl-cs-sk",
        languages: "Polish, Czech, Slovak",
        file: ModelFile {
            file: "pl-cs-sk.tzf",
            gz_size: 31813790,
            size: 39697123,
            gz_sha256: "571550b959e5214de3d8426db75cf108eda63bb532795200c32f0838fbb91849",
        },
    },
    Pack {
        name: "ro-sq",
        languages: "Romanian, Albanian",
        file: ModelFile {
            file: "ro-sq.tzf",
            gz_size: 36809390,
            size: 41175750,
            gz_sha256: "3ded1e7a2330cf38ebabbf1521d90f91ab6f3c32fbf01be009910fc190546d91",
        },
    },
    Pack {
        name: "tg",
        languages: "Tajik",
        file: ModelFile {
            file: "tg.tzf",
            gz_size: 36742404,
            size: 41182427,
            gz_sha256: "33eaf337b15c98673606e8865be06aa5847c329aed16fd623ac80cdf46592785",
        },
    },
    Pack {
        name: "ta-te-kn-ml",
        languages: "Tamil, Telugu, Kannada, Malayalam",
        file: ModelFile {
            file: "ta-te-kn-ml.tzf",
            gz_size: 38749394,
            size: 43324246,
            gz_sha256: "650a602c38c3472f0edc7aed79419fa059dc1b8887dc2e49e2333503add04853",
        },
    },
    Pack {
        name: "tt-ba",
        languages: "Tatar, Bashkir",
        file: ModelFile {
            file: "tt-ba.tzf",
            gz_size: 37754690,
            size: 42248672,
            gz_sha256: "ef115fb5378a2dfed47504c39383fb64a57561fdc417044e1732a2959b7feb7c",
        },
    },
    Pack {
        name: "th-lo",
        languages: "Thai, Lao",
        file: ModelFile {
            file: "th-lo.tzf",
            gz_size: 36804890,
            size: 41183271,
            gz_sha256: "eb8454822468b5d6b84846cd51ad92b1714278d435cefb818f8b43de68916e5c",
        },
    },
    Pack {
        name: "tr-az",
        languages: "Turkish, Azerbaijani",
        file: ModelFile {
            file: "tr-az.tzf",
            gz_size: 31313514,
            size: 37020527,
            gz_sha256: "84120b4649fa4d0d44888ef149d03cac9e4cdfd895d3dd17739f07cc63c85f67",
        },
    },
    Pack {
        name: "tk",
        languages: "Turkmen",
        file: ModelFile {
            file: "tk.tzf",
            gz_size: 36778359,
            size: 41178490,
            gz_sha256: "17c8a03f92f6a80f3d20536fea81b685b8fe801f7b2226c767cf0f27fb27c967",
        },
    },
    Pack {
        name: "uz",
        languages: "Uzbek, English",
        file: ModelFile {
            file: "uz.tzf",
            gz_size: 34192850,
            size: 39151265,
            gz_sha256: "525696fb30a35ca5adb5615faec55553f451b9c2aa5401b33fa15bec2ae833b6",
        },
    },
    Pack {
        name: "vi",
        languages: "Vietnamese",
        file: ModelFile {
            file: "vi.tzf",
            gz_size: 36794081,
            size: 41179177,
            gz_sha256: "3181dd5e2382c447fb09e204b90dd43f5cf93d44dab32ee20bb2b162cee139bb",
        },
    },
];

pub fn find(name: &str) -> Option<&'static Pack> {
    PACKS.iter().find(|pack| pack.name == name)
}

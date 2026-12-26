//! ISO 639 codes as discs write them.

/// (639-1, 639-2/T, 639-2/B, English name)
const LANGUAGES: &[(&str, &str, &str, &str)] = &[
    ("en", "eng", "eng", "English"), ("fr", "fra", "fre", "French"), ("de", "deu", "ger", "German"),
    ("es", "spa", "spa", "Spanish"), ("it", "ita", "ita", "Italian"), ("pt", "por", "por", "Portuguese"),
    ("nl", "nld", "dut", "Dutch"), ("sv", "swe", "swe", "Swedish"), ("no", "nor", "nor", "Norwegian"),
    ("da", "dan", "dan", "Danish"), ("fi", "fin", "fin", "Finnish"), ("is", "isl", "ice", "Icelandic"),
    ("pl", "pol", "pol", "Polish"), ("cs", "ces", "cze", "Czech"), ("sk", "slk", "slo", "Slovak"),
    ("hu", "hun", "hun", "Hungarian"), ("ro", "ron", "rum", "Romanian"), ("bg", "bul", "bul", "Bulgarian"),
    ("el", "ell", "gre", "Greek"), ("tr", "tur", "tur", "Turkish"), ("ru", "rus", "rus", "Russian"),
    ("uk", "ukr", "ukr", "Ukrainian"), ("hr", "hrv", "hrv", "Croatian"), ("sr", "srp", "srp", "Serbian"),
    ("sl", "slv", "slv", "Slovenian"), ("et", "est", "est", "Estonian"), ("lv", "lav", "lav", "Latvian"),
    ("lt", "lit", "lit", "Lithuanian"), ("he", "heb", "heb", "Hebrew"), ("ar", "ara", "ara", "Arabic"),
    ("fa", "fas", "per", "Persian"), ("hi", "hin", "hin", "Hindi"), ("ta", "tam", "tam", "Tamil"),
    ("te", "tel", "tel", "Telugu"), ("bn", "ben", "ben", "Bengali"), ("ur", "urd", "urd", "Urdu"),
    ("th", "tha", "tha", "Thai"), ("vi", "vie", "vie", "Vietnamese"), ("id", "ind", "ind", "Indonesian"),
    ("ms", "msa", "may", "Malay"), ("zh", "zho", "chi", "Chinese"), ("ja", "jpn", "jpn", "Japanese"),
    ("ko", "kor", "kor", "Korean"), ("ca", "cat", "cat", "Catalan"), ("eu", "eus", "baq", "Basque"),
    ("gl", "glg", "glg", "Galician"), ("cy", "cym", "wel", "Welsh"), ("ga", "gle", "gle", "Irish"),
    ("la", "lat", "lat", "Latin"), ("mk", "mkd", "mac", "Macedonian"), ("sq", "sqi", "alb", "Albanian"),
    ("ka", "kat", "geo", "Georgian"), ("hy", "hye", "arm", "Armenian"), ("kk", "kaz", "kaz", "Kazakh"),
];

fn find(code: &str) -> Option<&'static (&'static str, &'static str, &'static str, &'static str)> {
    let code = code.trim().to_ascii_lowercase();
    // `iw` and `in` are the old codes for Hebrew and Indonesian that DVDs still carry.
    let code = match code.as_str() {
        "iw" => "he",
        "in" => "id",
        other => other,
    };
    LANGUAGES.iter().find(|l| l.0 == code || l.1 == code || l.2 == code)
}

/// Any ISO 639 code to the 639-2/B form Matroska wants ("en" -> "eng"). Unknown codes pass through.
pub fn to_639_2(code: &str) -> String {
    find(code).map_or_else(|| code.trim().to_ascii_lowercase(), |l| l.2.to_owned())
}

/// "eng" -> "English". Unknown codes come back as they are; an empty code is "Unknown".
pub fn name(code: &str) -> String {
    match find(code) {
        Some(l) => l.3.to_owned(),
        None if code.trim().is_empty() || code == "und" => "Unknown".to_owned(),
        None => code.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn codes() {
        assert_eq!(super::to_639_2("fr"), "fre");
        assert_eq!(super::to_639_2("deu"), "ger");
        assert_eq!(super::name("iw"), "Hebrew");
        assert_eq!(super::name(""), "Unknown");
    }
}

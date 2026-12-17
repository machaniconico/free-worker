use crate::error::{CoreError, CoreResult};

#[derive(Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextEncoding {
    #[default]
    Auto,
    #[serde(rename = "utf-8")]
    Utf8,
    Cp932,
}

pub struct DecodedText {
    pub text: String,
    pub encoding: &'static str,
    pub had_bom: bool,
}

pub fn decode_text(bytes: &[u8], requested: TextEncoding) -> CoreResult<DecodedText> {
    if bytes.starts_with(&[255, 254]) || bytes.starts_with(&[254, 255]) {
        return Err(CoreError::validation_coded(
            "unsupported_encoding",
            "UTF-16 には対応していません",
        ));
    }
    let invalid = || {
        CoreError::validation_coded(
            "undecodable_encoding",
            "指定された文字コードで読み取れません",
        )
    };
    if requested != TextEncoding::Cp932 {
        let bom_free = bytes.strip_prefix(&[239, 187, 191]);
        match std::str::from_utf8(bom_free.unwrap_or(bytes)) {
            Ok(text) => {
                return Ok(DecodedText {
                    text: text.to_owned(),
                    encoding: "utf-8",
                    had_bom: bom_free.is_some(),
                })
            }
            Err(_) if bom_free.is_some() || requested == TextEncoding::Utf8 => {
                return Err(invalid())
            }
            Err(_) => {}
        }
    }
    let text = encoding_rs::SHIFT_JIS
        .decode_without_bom_handling_and_without_replacement(bytes)
        .ok_or_else(invalid)?;
    Ok(DecodedText {
        text: text.into_owned(),
        encoding: "cp932",
        had_bom: false,
    })
}

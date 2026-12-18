//! Bank description matching only. Always retain the original description.
pub fn normalize(raw: &str) -> String {
    const KANA:&str="。「」、・ヲァィゥェォャュョッーアイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワン゛゜";
    let mut s = String::new();
    for ch in raw.chars() {
        let c = match ch {
            '！'..='～' => char::from_u32(ch as u32 - 0xfee0).unwrap(),
            '｡'..='ﾟ' => KANA.chars().nth(ch as usize - 0xff61).unwrap(),
            'ぁ'..='ゖ' => char::from_u32(ch as u32 + 0x60).unwrap(),
            '　' => continue,
            _ => ch,
        };
        if matches!(c, '゛' | '゜') {
            let pairs = if c == '゛' {
                (
                    "ウカキクケコサシスセソタチツテトハヒフヘホワヲ",
                    "ヴガギグゲゴザジズゼゾダヂヅデドバビブベボヷヺ",
                )
            } else {
                ("ハヒフヘホ", "パピプペポ")
            };
            if let Some(last) = s.pop() {
                if let Some((_, v)) = pairs
                    .0
                    .chars()
                    .zip(pairs.1.chars())
                    .find(|(k, _)| *k == last)
                {
                    s.push(v);
                    continue;
                }
                s.push(last);
            }
        }
        s.push(c)
    }
    for token in [
        "株式会社",
        "(株)",
        "㈱",
        "有限会社",
        "(有)",
        "㈲",
        "合同会社",
        "(同)",
        "カ)",
        "(カ",
        "ユ)",
        "(ユ",
        "ド)",
        "(ド",
    ] {
        s = s.replace(token, "")
    }
    s.chars()
        .filter(|c| !c.is_whitespace() && !"().,・".contains(*c))
        .map(|c| match c {
            'ー' | '‐' | '−' | '–' | '—' => '-',
            'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' | 'ッ' | 'ャ' | 'ュ' | 'ョ' | 'ヮ' => {
                char::from_u32(c as u32 + 1).unwrap()
            }
            _ => c.to_ascii_uppercase(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::normalize;
    #[test]
    fn normalizes_kana_and_company_names_without_losing_literal_symbols() {
        assert_eq!(normalize("（株）　ｶﾞｯﾂ･ﾊﾟｰｸ ｳﾞｨ"), "ガツツパ-クヴイ");
        assert_eq!(
            normalize("合同会社 きゃっとＡｂｃ＿１００％"),
            "キヤツトABC_100%"
        );
    }
}

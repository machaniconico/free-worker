use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::obligations::{
    create_obligation, get_obligation, update_obligation, CreateObligationInput, Obligation,
    UpdateObligationInput,
};
use crate::util::csv::parse_csv;

pub struct SourceSeed {
    pub id: &'static str,
    pub title: &'static str,
    pub url: &'static str,
    pub note: &'static str,
}

pub const CHECKED_ON: &str = "2026-06-09";

pub const SOURCES: &[SourceSeed] = &[
    SourceSeed {
        id: "S1",
        title: "国税庁 No.2090 新たに事業を始めたときの届出など",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2090.htm",
        note: "開業時の代表的届出と期限。",
    },
    SourceSeed {
        id: "S2",
        title: "国税庁 No.2070 青色申告制度",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2070.htm",
        note: "青色申告、帳簿保存、承認申請の期限、特別控除。",
    },
    SourceSeed {
        id: "S3",
        title: "国税庁 No.6498 適格請求書等保存方式(インボイス制度)",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shohi/6498.htm",
        note: "インボイス制度の概要、登録、登録後の義務。",
    },
    SourceSeed {
        id: "S4",
        title: "国税庁 No.6625 適格請求書等の記載事項",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shohi/6625.htm",
        note: "適格請求書の記載事項と保存期間。",
    },
    SourceSeed {
        id: "S5",
        title: "国税庁 No.6902 「総額表示」の義務付け",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shohi/6902.htm",
        note: "消費者向け価格の税込表示。",
    },
    SourceSeed {
        id: "S6",
        title: "消費者庁 特定商取引法ガイド 通信販売",
        url: "https://www.no-trouble.caa.go.jp/what/mailorder/",
        note: "広告表示事項、最終確認画面、返品特約等。",
    },
    SourceSeed {
        id: "S7",
        title: "公正取引委員会 フリーランス法特設サイト",
        url: "https://www.jftc.go.jp/freelancelaw_2024/index.html",
        note: "取引条件明示、支払期日、禁止行為等。",
    },
    SourceSeed {
        id: "S8",
        title: "厚生労働省 フリーランスとして業務を行う方等へ",
        url: "https://www.mhlw.go.jp/stf/seisakunitsuite/bunya/koyou_roudou/koyoukintou/zaitaku/index_00002.html",
        note: "フリーランス法・就業環境整備。",
    },
    SourceSeed {
        id: "S9",
        title: "個人情報保護委員会 法令・ガイドライン等",
        url: "https://www.ppc.go.jp/personalinfo/legal/",
        note: "個人情報保護法、ガイドライン、FAQ。",
    },
    SourceSeed {
        id: "S10",
        title: "消費者庁 景品表示法",
        url: "https://www.caa.go.jp/policies/policy/representation/fair_labeling/",
        note: "不当表示、ステマ等の表示規制。",
    },
    SourceSeed {
        id: "S11",
        title: "文化庁 著作権施策に関する総合案内ページ",
        url: "https://www.bunka.go.jp/seisaku/chosakuken/",
        note: "著作権の基本、契約書作成支援等。",
    },
    SourceSeed {
        id: "S12",
        title: "特許庁 商標",
        url: "https://www.jpo.go.jp/system/trademark/index.html",
        note: "屋号・サービス名・商品名の権利確認。",
    },
    SourceSeed {
        id: "S13",
        title: "金融庁 商品券(プリペイドカード)の払戻しについて",
        url: "https://www.fsa.go.jp/policy/prepaid/",
        note: "前払式支払手段。独自ポイント設計の注意。",
    },
    SourceSeed {
        id: "S14",
        title: "Claude Code Docs Overview",
        url: "https://code.claude.com/docs/en/overview",
        note: "開発支援機能。",
    },
    SourceSeed {
        id: "S15",
        title: "OpenAI Developers Codex Docs",
        url: "https://developers.openai.com/codex/cloud",
        note: "Codex 公式ドキュメント。",
    },
    SourceSeed {
        id: "S16",
        title: "国税庁 電子帳簿保存法（電子取引データ保存）",
        url: "https://www.nta.go.jp/law/joho-zeikaishaku/sonota/jirei/index.htm",
        note: "電子取引3要件検索（日付・金額・取引先）・SHA-256・論理削除・7年保存",
    },
    SourceSeed {
        id: "S17",
        title: "国税庁 インボイス経過措置(80%/70%/50%/30%)・2割／3割特例・簡易課税への移行",
        url: "https://www.nta.go.jp/taxes/shiraberu/zeimokubetsu/shohi/keigenzeiritsu/invoice-review/index.htm",
        note: "消費税方式比較・経過措置期限アラート・簡易課税選択届出の原則期限と移行特例",
    },
    SourceSeed {
        id: "S18",
        title: "国税庁 減価償却(No.2100)・一括(No.5403)・少額特例(No.5408) / 総務省 償却資産税",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2100.htm",
        note: "固定資産台帳・少額資産特例の取得日別基準・年300万円上限・定額法・償却資産申告の免税点は令和8年度まで150万円、令和9年度以後180万円",
    },
    SourceSeed {
        id: "S19",
        title: "国税庁 印紙税 第17号文書（受取書 No.7105・No.7141・電子非課税）",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/inshi/7105.htm",
        note: "領収書印紙アラート（電子PDF非課税・紙5万円以上200円〜・クレカ非課税）",
    },
    SourceSeed {
        id: "S20",
        title: "国税庁 法定調書・支払調書(No.7431)・源泉徴収(No.2792)・納期特例(No.2505)",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/hotei/7431.htm",
        note: "外注源泉徴収・翌月10日納付 vs 納期特例(7/10,1/20)・支払調書5万円超判定",
    },
    SourceSeed {
        id: "S21",
        title: "総務省 個人事業税 / 国税庁 予定納税(No.2040)",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2040.htm",
        note: "個人事業税（290万控除・青色控除前所得）＆予定納税（7/31, 11/30）",
    },
    SourceSeed {
        id: "S22",
        title: "国税庁 所得税の税率(No.2260)・基礎控除(No.1199)・所得控除(No.1100)・小規模企業共済等掛金(No.1135)",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2260.htm",
        note: "累進税率・復興特別所得税2.1%・所得控除・控除証明書トラッカー",
    },
    SourceSeed {
        id: "S23",
        title: "国税庁 副業の確定申告(No.1900)・給与所得控除(No.1410) / 総務省 個人住民税",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/1900.htm",
        note: "副業給与合算・20万円ルール（住民税申告要の注意）・住民税普通徴収確認",
    },
    SourceSeed {
        id: "S24",
        title: "国税庁 青色事業専従者給与(No.2075)・年末調整(No.2662)",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2075.htm",
        note: "任意給与モジュール：専従者届出・控除重複禁止・年末調整チェック",
    },
    SourceSeed {
        id: "S25",
        title: "厚生労働省 国民健康保険の保険料・保険税",
        url: "https://www.mhlw.go.jp/stf/newpage_21517.html",
        note: "国民健康保険料の概算・賦課限度額・社会保険料控除",
    },
    SourceSeed {
        id: "S26",
        title: "国税庁 令和7年分の確定申告書・決算書・収支内訳書",
        url: "https://www.nta.go.jp/taxes/shiraberu/shinkoku/syotoku/r07.htm",
        note: "申告準備シートの表示順。対象年分の様式と照合すること",
    },
    SourceSeed {
        id: "S27",
        title: "国税庁 必要経費の知識（No.2210）",
        url: "https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2210.htm",
        note: "家事関連費と事業利用分の確認",
    },
];

const ACTION_CHECKLIST_CSV: &str =
    include_str!("../../../docs/reference/action_checklist.csv");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedChecklistResult {
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub total: usize,
}

/// 出典(S1..S27)を冪等に投入する。
pub fn seed_sources(conn: &mut Connection) -> CoreResult<()> {
    let tx = conn.transaction()?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO sources (id, title, url, checked_on, note)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET title = excluded.title, url = excluded.url, note = excluded.note
             WHERE sources.title IS NOT excluded.title OR sources.url IS NOT excluded.url
                OR sources.note IS NOT excluded.note",
        )?;
        for (index, source) in SOURCES.iter().enumerate() {
            let phase34 = index >= 15;
            let checked_on = match source.id {
                "S26" | "S27" => "2026-12-18",
                _ if phase34 => "2026-11-28",
                _ => CHECKED_ON,
            };
            let changed = stmt.execute(params![source.id, source.title, source.url, checked_on, source.note])?;
            if phase34 && changed > 0 {
                let details = serde_json::json!({ "title": source.title, "url": source.url });
                write_audit(&tx, "system", "seed", "source", Some(source.id.into()), None::<&()>, Some(&details))?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// action_checklist.csv から obligations を冪等シードする。
pub fn seed_checklist(conn: &mut Connection, csv_text: Option<&str>) -> CoreResult<SeedChecklistResult> {
    let rows = parse_csv(csv_text.unwrap_or(ACTION_CHECKLIST_CSV));
    let mut inserted = 0;
    let mut updated = 0;
    let mut unchanged = 0;

    for row in &rows {
        let phase = required_col(row, "フェーズ")?;
        let category = required_col(row, "分類")?;
        let task = required_col(row, "タスク")?;
        let priority = row
            .get("優先度")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("未設定");
        let evidence = row
            .get("証跡/成果物")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("未設定");
        let status = match row.get("状態").map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(s) if s != "未" => s.to_string(),
            _ => "未着手".to_string(),
        };
        let source_id = row
            .get("主な出典")
            .and_then(|s| first_source_id(s));
        let description = format!("フェーズ: {phase}\n優先度: {priority}\n証跡/成果物: {evidence}");

        let existing_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM obligations WHERE category = ?1 AND title = ?2",
                params![category, task],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(id) = existing_id {
            if let Some(current) = get_obligation(conn, id)? {
                if same_seeded(&current, &category, &task, &description, &status, &source_id) {
                    unchanged += 1;
                    continue;
                }
            }
            update_obligation(
                conn,
                id,
                UpdateObligationInput {
                    category: Some(category),
                    title: Some(task),
                    description: Some(Some(description)),
                    due_date: Some(None),
                    recurrence: Some(None),
                    status: Some(status),
                    source_id: Some(source_id),
                    evidence_attachment_id: Some(None),
                },
                "seed",
            )?;
            updated += 1;
        } else {
            create_obligation(
                conn,
                CreateObligationInput {
                    category,
                    title: task,
                    description: Some(description),
                    due_date: None,
                    recurrence: None,
                    status: Some(status),
                    source_id,
                    evidence_attachment_id: None,
                },
                "seed",
            )?;
            inserted += 1;
        }
    }

    Ok(SeedChecklistResult {
        inserted,
        updated,
        unchanged,
        total: rows.len(),
    })
}

fn required_col(row: &std::collections::HashMap<String, String>, key: &str) -> CoreResult<String> {
    match row.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(v) => Ok(v.to_string()),
        None => Err(CoreError::validation(format!(
            "checklist column is required: {key}"
        ))),
    }
}

fn first_source_id(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'S' && i + 1 < bytes.len() {
            let rest = &value[i + 1..];
            if rest.starts_with("10")
                || rest.starts_with("11")
                || rest.starts_with("12")
                || rest.starts_with("13")
                || rest.starts_with("14")
                || rest.starts_with("15")
            {
                return Some(format!("S{}", &rest[..2]));
            }
            let ch = bytes[i + 1];
            if (b'1'..=b'9').contains(&ch) {
                return Some(format!("S{}", ch as char));
            }
        }
        i += 1;
    }
    None
}

fn same_seeded(
    current: &Obligation,
    category: &str,
    title: &str,
    description: &str,
    status: &str,
    source_id: &Option<String>,
) -> bool {
    current.category == category
        && current.title == title
        && current.description.as_deref() == Some(description)
        && current.due_date.is_none()
        && current.recurrence.is_none()
        && current.status == status
        && &current.source_id == source_id
        && current.evidence_attachment_id.is_none()
}

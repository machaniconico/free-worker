use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::services::products::list_products;
use crate::services::profile::{list_profiles, BusinessProfile};

pub const GENERATABLE_DOC_TYPES: &[&str] = &["tokushoho", "terms", "privacy"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedDraft {
    pub doc_type: String,
    pub title: String,
    pub version_label: String,
    pub body: String,
    pub source_ids: Vec<String>,
    pub placeholder_count: usize,
}

fn ph(value: Option<&str>, hint: &str) -> String {
    match value.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => v.to_string(),
        None => format!("〔要記入: {hint}〕"),
    }
}

fn first_profile(conn: &Connection) -> CoreResult<Option<BusinessProfile>> {
    Ok(list_profiles(conn)?.into_iter().next())
}

fn count_placeholders(body: &str) -> usize {
    body.matches("〔要記入:").count()
}

pub fn generate_tokushoho(conn: &Connection) -> CoreResult<GeneratedDraft> {
    let p = first_profile(conn)?;
    let products = list_products(conn)?;
    let price_line = if !products.is_empty() {
        "各商品ページに税込価格を表示します。"
    } else {
        "〔要記入: 販売価格(税込総額表示)〕"
    };
    let env_line = if products.iter().any(|x| x.operating_environment.is_some()) {
        "各商品ページに記載します。"
    } else {
        "〔要記入: 対応OS/アプリ/バージョン等の動作環境〕"
    };
    let invoice_line = match p.as_ref().and_then(|x| x.invoice_registration_number.as_deref()) {
        Some(no) if !no.is_empty() => format!("適格請求書発行事業者登録番号: {no}"),
        _ => "適格請求書発行事業者登録番号: 〔未登録の場合は記載不要〕".to_string(),
    };
    let trade = p.as_ref().map(|x| x.trade_name.as_str());

    let lines = vec![
        "# 特定商取引法に基づく表記".to_string(),
        String::new(),
        format!("販売業者: {}", ph(trade, "屋号または氏名")),
        format!(
            "運営責任者: {}",
            ph(trade, "運営責任者名(個人の場合は本人名)")
        ),
        "所在地: 〔要記入: 公開所在地。自宅公開を避ける場合はバーチャルオフィス等。請求があれば遅滞なく開示〕".to_string(),
        "電話番号: 〔要記入: 連絡可能な電話番号(請求があれば遅滞なく開示)〕".to_string(),
        "メールアドレス/問い合わせ: 〔要記入: 連絡先メールまたは問い合わせフォームURL〕".to_string(),
        format!("販売価格: {price_line}"),
        "商品代金以外の必要料金: 〔要記入: 決済手数料・通信費・振込手数料など〕".to_string(),
        "支払方法: 〔要記入: クレジットカード/銀行振込/プラットフォーム決済など〕".to_string(),
        "支払時期: 〔要記入: 申込時/更新日/無料期間終了後など〕".to_string(),
        "引渡し・提供時期: 〔要記入: ダウンロードURL発行/会員権限付与/講座公開日など〕".to_string(),
        "返品・キャンセル・解除: 〔要記入: デジタル商品の性質・サブスク解約方法・解約後の閲覧可否・返金条件〕".to_string(),
        format!("動作環境: {env_line}"),
        invoice_line,
        String::new(),
        "— 本表記は草案です。公開前に消費者庁 特定商取引法ガイド(通信販売)に照らし、実際の販売形態・居住地・公開方針に合わせて確認してください。".to_string(),
    ];
    let body = lines.join("\n");
    let placeholder_count = count_placeholders(&body);
    Ok(GeneratedDraft {
        doc_type: "tokushoho".into(),
        title: "特定商取引法に基づく表記(草案)".into(),
        version_label: "draft".into(),
        body,
        source_ids: vec!["S5".into(), "S6".into()],
        placeholder_count,
    })
}

pub fn generate_terms(conn: &Connection) -> CoreResult<GeneratedDraft> {
    let p = first_profile(conn)?;
    let name = ph(p.as_ref().map(|x| x.trade_name.as_str()), "屋号または氏名");
    let lines = vec![
        "# 利用規約".to_string(),
        String::new(),
        format!("本規約は、{name}(以下「当方」)が提供する商品・サービスの利用条件を定めるものです。"),
        String::new(),
        "## 第1条(適用範囲)".to_string(),
        "本規約は、利用者と当方との間の本サービスの利用に関わる一切の関係に適用されます。".to_string(),
        "## 第2条(アカウント登録と管理)".to_string(),
        "利用者は、登録情報を正確に保ち、アカウントを自己の責任で管理するものとします。".to_string(),
        "## 第3条(商品・会員サービスの内容)".to_string(),
        "〔要記入: 提供する商品・会員サービスの範囲、ダウンロード/講座/会員限定投稿等の内容〕".to_string(),
        "## 第4条(料金、支払い、更新、解約)".to_string(),
        "料金は税込価格を商品ページおよび決済画面で表示します。〔要記入: 更新周期・更新価格・解約方法・解約期限・無料期間終了後の扱い〕".to_string(),
        "## 第5条(デジタル商品のライセンス)".to_string(),
        "〔要記入: 利用範囲(購入者本人のみ/商用利用可否)、再配布・転売・改変・生成AI学習への投入の禁止、成果物への組込み可否、クレジット表記要否〕".to_string(),
        "## 第6条(禁止事項)".to_string(),
        "法令違反、第三者の権利侵害、不正アクセス、再配布・転売、当方の運営を妨害する行為を禁止します。".to_string(),
        "## 第7条(知的財産権)".to_string(),
        "本サービスおよび提供物に関する著作権その他の知的財産権は当方または正当な権利者に帰属します。".to_string(),
        "## 第8条(投稿・コミュニティ機能)".to_string(),
        "〔要記入: コミュニティ機能がある場合の投稿ルール・削除条件。無い場合は本条を削除〕".to_string(),
        "## 第9条(サービスの停止・変更・終了)".to_string(),
        "当方は、必要と判断した場合、利用者へ通知のうえ本サービスを変更・停止・終了できるものとします。".to_string(),
        "## 第10条(返金・キャンセル)".to_string(),
        "〔要記入: デジタル商品の返金条件、サブスク解約後の扱い〕".to_string(),
        "## 第11条(免責・責任制限)".to_string(),
        "当方は、法令で許容される範囲で、本サービスに関する損害について責任を負わないものとします。".to_string(),
        "## 第12条(準拠法・管轄)".to_string(),
        "本規約は日本法に準拠します。〔要記入: 合意管轄裁判所〕".to_string(),
        "## 第13条(規約の変更)".to_string(),
        "当方は本規約を変更することがあります。変更後の規約は、当方所定の方法で通知・掲示した時点から効力を生じます。".to_string(),
        String::new(),
        "— 本規約は草案です。公開前に専門家確認を推奨します。".to_string(),
    ];
    let body = lines.join("\n");
    let placeholder_count = count_placeholders(&body);
    Ok(GeneratedDraft {
        doc_type: "terms".into(),
        title: "利用規約(草案)".into(),
        version_label: "draft".into(),
        body,
        source_ids: vec!["S6".into()],
        placeholder_count,
    })
}

pub fn generate_privacy(conn: &Connection) -> CoreResult<GeneratedDraft> {
    let p = first_profile(conn)?;
    let trade = p.as_ref().map(|x| x.trade_name.as_str());
    let name = ph(trade, "屋号または氏名");
    let contact = ph(trade, "問い合わせ窓口");
    let lines = vec![
        "# プライバシーポリシー".to_string(),
        String::new(),
        format!("{name}(以下「当方」)は、利用者の個人情報を以下の方針に基づき取り扱います。"),
        String::new(),
        "## 1. 取得する情報".to_string(),
        "氏名、メールアドレス、決済識別子、注文履歴、問い合わせ内容、アクセスログ等。".to_string(),
        "## 2. 利用目的".to_string(),
        "商品提供、本人確認、課金、問い合わせ対応、メール配信、サービス改善、不正防止、法令対応のため。".to_string(),
        "## 3. 第三者提供".to_string(),
        "法令に基づく場合を除き、本人の同意なく第三者に提供しません。".to_string(),
        "## 4. 委託先".to_string(),
        "〔要記入: 決済代行・ECプラットフォーム・メール配信等の委託先の種類〕".to_string(),
        "## 5. 保管期間".to_string(),
        "税務・契約・問い合わせ対応に必要な期間保管し、目的達成後は適切に消去します。".to_string(),
        "## 6. 安全管理".to_string(),
        "アクセス制限、2要素認証、暗号化、バックアップ、権限管理等の安全管理措置を講じます。".to_string(),
        "## 7. 開示・訂正・利用停止等".to_string(),
        format!("保有個人データの開示・訂正・利用停止等の請求は、{contact}までご連絡ください。"),
        "## 8. Cookie・解析ツール".to_string(),
        "〔要記入: アクセス解析・広告タグの利用有無と内容。利用しない場合はその旨〕".to_string(),
        String::new(),
        "— 本ポリシーは草案です。個人情報保護委員会のガイドラインに照らし、公開前に確認してください。".to_string(),
    ];
    let body = lines.join("\n");
    let placeholder_count = count_placeholders(&body);
    Ok(GeneratedDraft {
        doc_type: "privacy".into(),
        title: "プライバシーポリシー(草案)".into(),
        version_label: "draft".into(),
        body,
        source_ids: vec!["S9".into()],
        placeholder_count,
    })
}

pub fn generate_legal_draft(conn: &Connection, doc_type: &str) -> CoreResult<GeneratedDraft> {
    match doc_type {
        "tokushoho" => generate_tokushoho(conn),
        "terms" => generate_terms(conn),
        "privacy" => generate_privacy(conn),
        _ => Err(CoreError::validation_coded(
            "invalid_doc_type",
            format!(
                "invalid docType: {doc_type}. allowed: {}",
                GENERATABLE_DOC_TYPES.join(", ")
            ),
        )),
    }
}

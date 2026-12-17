# compliance_sources.md — 出典とアプリ管理項目

S1〜S15 の確認日は 2026-06-09。一次情報は `docs/reference/sources.md` を参照。

| ID | 出典 | アプリで管理する項目 |
|---|---|---|
| S1 | 国税庁 開業時の届出(No.2090) | 開業届・期限(事業プロフィール / チェックリスト) |
| S2 | 国税庁 青色申告(No.2070) | 青色申告承認申請・帳簿保存 |
| S3 | 国税庁 インボイス制度(No.6498) | 適格請求書発行事業者登録の有無 |
| S4 | 国税庁 適格請求書の記載事項(No.6625) | 請求書の記載項目・保存 |
| S5 | 国税庁 総額表示(No.6902) | 商品価格の税込表示(掲載前チェック) |
| S6 | 消費者庁 特商法 通信販売 | 特商法表記・最終確認画面・返品特約・継続課金条件(掲載前チェック) |
| S7 | 公正取引委員会 フリーランス法 | 取引条件明示・支払期日 |
| S8 | 厚労省 フリーランス就業環境 | 受託契約の整備 |
| S9 | 個人情報保護委員会 | 顧客情報の最小化・安全管理(顧客・同意) |
| S10 | 消費者庁 景品表示法 | 広告根拠・ステマ表記 |
| S11 | 文化庁 著作権 | 素材/AI生成物の権利処理(コンテンツ制作) |
| S12 | 特許庁 商標 | 屋号・商品名の商標確認 |
| S13 | 金融庁 前払式支払手段 | 独自ポイント/コイン設計時の確認 |
| S14/S15 | Claude Code / Codex Docs | 開発支援ツールの位置づけ |

## Phase 3–4 の出典

確認日 2026-11-28。年度別ルールパックと各機能が参照する出典の一覧。

| ID | 出典 | アプリで管理する項目 |
|---|---|---|
| S16 | [国税庁 電子帳簿保存法（電子取引データ保存）](https://www.nta.go.jp/law/joho-zeikaishaku/sonota/jirei/index.htm) | 電子取引3要件検索（日付・金額・取引先）・SHA-256・論理削除・7年保存 |
| S17 | [国税庁 インボイス経過措置(80%/70%/50%/30%)・2割／3割特例・簡易課税への移行](https://www.nta.go.jp/taxes/shiraberu/zeimokubetsu/shohi/keigenzeiritsu/invoice-review/index.htm) | 消費税方式比較・経過措置期限アラート・簡易課税選択届出の原則期限と移行特例 |
| S18 | [国税庁 減価償却のあらまし No.2100](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2100.htm)・[長崎市 償却資産に対する課税](https://www.city.nagasaki.lg.jp/page/2542.html) | 固定資産台帳・少額資産特例の取得日別基準・年300万円上限・定額法・償却資産の免税点（令和8年度まで150万円、令和9年度以後180万円） |
| S19 | [国税庁 印紙税 第17号文書（受取書 No.7105・No.7141・電子非課税）](https://www.nta.go.jp/taxes/shiraberu/taxanswer/inshi/7105.htm) | 領収書印紙アラート（電子PDF非課税・紙5万円以上200円〜・クレカ非課税） |
| S20 | [国税庁 法定調書・支払調書(No.7431)・源泉徴収(No.2792)・納期特例(No.2505)](https://www.nta.go.jp/taxes/shiraberu/taxanswer/hotei/7431.htm) | 外注源泉徴収・翌月10日納付 vs 納期特例(7/10,1/20)・支払調書5万円超判定 |
| S21 | [総務省 個人事業税 / 国税庁 予定納税(No.2040)](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2040.htm) | 個人事業税（290万控除・青色控除前所得）＆予定納税（7/31, 11/30） |
| S22 | [国税庁 所得税の税率(No.2260)・基礎控除(No.1199)・所得控除(No.1100)・小規模企業共済等掛金(No.1135)](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2260.htm) | 累進税率・復興特別所得税2.1%・所得控除・控除証明書トラッカー |
| S23 | [国税庁 副業の確定申告(No.1900)・給与所得控除(No.1410) / 総務省 個人住民税](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/1900.htm) | 副業給与合算・20万円ルール（住民税申告要の注意）・住民税普通徴収確認 |
| S24 | [国税庁 青色事業専従者給与(No.2075)・年末調整(No.2662)](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2075.htm) | 任意給与モジュール：専従者届出・控除重複禁止・年末調整チェック |
| S25 | [厚生労働省 国民健康保険の保険料・保険税](https://www.mhlw.go.jp/stf/newpage_21517.html) | 国民健康保険料の概算・賦課限度額・社会保険料控除 |
| S26 | [国税庁 令和7年分の確定申告書・決算書・収支内訳書](https://www.nta.go.jp/taxes/shiraberu/shinkoku/syotoku/r07.htm) | 転記順の参考。対象年分の様式と照合 |
| S27 | [国税庁 必要経費の知識（No.2210）](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2210.htm) | 家事関連費・事業利用分の確認 |

S26・S27 の確認日は実装計画記載の資料を照合した日（2026-12-18）。公式サイトの再確認は未実施。

- 年間カレンダーの祝日と振替休日。[内閣府「国民の祝日」](https://www8.cao.go.jp/chosei/shukujitsu/gaiyou.html)
- 2025年分・2026年分の所得控除を確認する資料。[国税庁「基礎控除」](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/1199.htm)・[国税庁「給与所得控除」](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/1410.htm)
- 国民健康保険の年度別賦課限度額。[厚生労働省の賦課限度額資料](https://www.mhlw.go.jp/content/12401000/001768124.pdf)
- 国民健康保険の概算で例示する自治体の2025・2026年度料率。[新宿区「保険料の計算方法」](https://www.city.shinjuku.lg.jp/hoken/hoken01_001028.html)

公開済みルールパックの内容を改訂する際は新しいパックIDを付ける。既存IDとハッシュが異なる同梱パックは、元の内容と申告履歴を保ち、監査ログに競合を記録する。

最終判断は各公式窓口・専門家で確認すること(本アプリは管理・気づきの補助)。

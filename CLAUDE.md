# CLAUDE.md — free-worker

個人事業主・フリーランス(デジタルコンテンツ主体)向けローカルファースト業務支援アプリ。
詳細仕様は `docs/spec.md`、データ設計は `docs/data_model.md`、出典は `docs/compliance_sources.md`、脅威モデルは `docs/threat_model.md`。

## 非自明な制約 (繰り返しの間違いを防ぐ)

- **実行時クラウド非依存が絶対要件。** サーバは `127.0.0.1` のみbind。AI補助は任意アダプタ(既定OFF)で、未接続でも全機能が動くこと。ネット遮断テストを壊さない。
- **金額は整数(円・税込)で保持。** 丸め/税計算は `packages/core/src/util/money.ts` に集約。UI/サーバで独自に丸めない。
- **法令項目は出典IDを持つ。** チェックリスト/表示項目は `sources` (S1..S15) を参照し、確認日を保持。文面は実務メモであり最終判断はユーザー(専門家確認)に委ねる旨を消さない。
- 実装の役割分担・レビュー規約は `AGENTS.md`(Codex向け)に従う。

## Single Runtime

製品の実行環境は Tauri + Rust。新機能・本復元は Rust 側に実装し、旧 Node 版は互換性検証と保守に限定する。同じ DB での同時起動は禁止。
`packages/core/migrations/` は 0001〜0016 で凍結し、0017 以降は `crates/core/migrations/` にのみ追加する。旧 Node 版から新しい DB を開かない。
金額計算は Rust の `util/money.rs` に集約し、旧版との互換性を `fixtures/parity/` の独立した整数演算の期待値で検証する。

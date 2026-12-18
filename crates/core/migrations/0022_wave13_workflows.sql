-- [A] 外注注文→経費リンクの出自。リンク列は既存 expense_id のみ。
-- expense_id が NULL の行の origin は読み出し時に NULL として扱う(FK の SET NULL で残りうるため CHECK で縛らない)。
ALTER TABLE subcontractor_orders ADD COLUMN expense_link_origin TEXT
  CHECK(expense_link_origin IS NULL OR
        expense_link_origin IN ('manual','proposal_created','proposal_linked'));
UPDATE subcontractor_orders SET expense_link_origin = 'manual' WHERE expense_id IS NOT NULL;
-- 意図的に UNIQUE なし: 既存 DB の重複リンクで移行を失敗させない。一意性は Rust 側で新規/変更リンクに強制。
CREATE INDEX idx_subcontractor_orders_expense ON subcontractor_orders(expense_id);

-- [B] 売掛金の連絡記録と次回フォロー日。注文削除時は 0017 と同方針で CASCADE。
CREATE TABLE ar_followups (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
  contacted_on TEXT NOT NULL CHECK(length(contacted_on) = 10),
  channel TEXT NOT NULL
    CHECK(channel IN ('email','phone','chat','letter','in_person','other')),
  outcome TEXT NOT NULL DEFAULT 'no_response'
    CHECK(outcome IN ('no_response','promised','partial_paid','disputed','other')),
  next_follow_up_on TEXT CHECK(next_follow_up_on IS NULL OR
    (length(next_follow_up_on) = 10 AND next_follow_up_on >= contacted_on)),
  note TEXT CHECK(note IS NULL OR length(note) <= 1000),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_ar_followups_order ON ar_followups(order_id, contacted_on, id);
CREATE INDEX idx_ar_followups_next ON ar_followups(next_follow_up_on);

-- [D] 毎月の固定費見込み。帳簿記録ではなく予測専用。
CREATE TABLE cashflow_fixed_costs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 100),
  category TEXT NOT NULL CHECK(length(category) BETWEEN 1 AND 50),
  amount INTEGER NOT NULL CHECK(amount BETWEEN 1 AND 999999999999),
  day_of_month INTEGER NOT NULL CHECK(day_of_month BETWEEN 1 AND 31),
  start_month TEXT NOT NULL CHECK(length(start_month) = 7),
  end_month TEXT CHECK(end_month IS NULL OR
    (length(end_month) = 7 AND end_month >= start_month)),
  cash_account_id INTEGER REFERENCES cash_accounts(id) ON DELETE SET NULL,
  is_active INTEGER NOT NULL DEFAULT 1 CHECK(is_active IN (0,1)),
  note TEXT CHECK(note IS NULL OR length(note) <= 1000),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_cashflow_fixed_costs_active ON cashflow_fixed_costs(is_active, start_month);

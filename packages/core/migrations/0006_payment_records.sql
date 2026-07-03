-- 0006_payment_records.sql
-- 注文に対する入金記録。部分入金は payment_records の合計で表現する。

CREATE TABLE payment_records (
  id INTEGER PRIMARY KEY,
  order_id INTEGER NOT NULL REFERENCES orders(id),
  paid_on TEXT NOT NULL,
  amount INTEGER NOT NULL CHECK(amount > 0),
  method TEXT,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

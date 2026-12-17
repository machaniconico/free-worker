CREATE TABLE order_receivable_events (
    id INTEGER PRIMARY KEY,
    order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('payment','refund')),
    effective_on TEXT NOT NULL,
    status TEXT NOT NULL,
    claim_reduction INTEGER CHECK(claim_reduction >= 0),
    cash_refund INTEGER CHECK(cash_refund >= 0),
    legacy INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_receivable_events ON order_receivable_events(order_id, kind, effective_on, id);

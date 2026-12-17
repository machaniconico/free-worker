CREATE INDEX idx_orders_amount_id ON orders(subtotal_tax_included, id);
CREATE INDEX idx_expenses_amount_id ON expenses(amount_tax_included, id);

ALTER TABLE subcontractor_orders ADD COLUMN expected_delivery_on TEXT;
ALTER TABLE subcontractor_orders ADD COLUMN delivery_place TEXT;
ALTER TABLE subcontractor_orders ADD COLUMN inspection_required INTEGER NOT NULL DEFAULT 0 CHECK(inspection_required IN (0,1));
ALTER TABLE subcontractor_orders ADD COLUMN inspection_due_on TEXT;
ALTER TABLE subcontractor_orders ADD COLUMN payment_method TEXT CHECK(payment_method IN ('bank_transfer','cash'));
ALTER TABLE subcontractor_orders ADD COLUMN withholding_special_approved INTEGER NOT NULL DEFAULT 0 CHECK(withholding_special_approved IN (0,1));
ALTER TABLE subcontractor_orders ADD COLUMN obligation_confirmed_on TEXT;
ALTER TABLE subcontractor_orders ADD COLUMN reportable_reward INTEGER CHECK(reportable_reward >= 0);
ALTER TABLE subcontractor_orders ADD COLUMN withholding_category_at_order TEXT
  CHECK(withholding_category_at_order IN ('general_204','professional_tokurei'));

UPDATE subcontractor_orders
SET withholding_category_at_order = (
  SELECT withholding_category FROM vendors WHERE vendors.id = subcontractor_orders.vendor_id
);

CREATE INDEX idx_subcontractor_orders_confirmed ON subcontractor_orders(obligation_confirmed_on);

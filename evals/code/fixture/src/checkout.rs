use crate::audit::record_order;
use crate::dispatch::{apply_policy, DiscountPolicy};
use crate::inventory::reserve_stock;
use crate::pricing::compute_order_total;

#[derive(Debug, PartialEq, Eq)]
pub struct OrderReceipt {
    pub reservation: String,
    pub total_cents: u64,
    pub audit_entry: String,
}

pub fn process_order(
    order_id: &str,
    sku: &str,
    qty: u32,
    items: &[u64],
    policy: &dyn DiscountPolicy,
) -> Result<OrderReceipt, String> {
    let reservation = reserve_stock(sku, qty)?;
    let gross = compute_order_total(items);
    let discount = apply_policy(policy, gross);
    let total_cents = gross.saturating_sub(discount);
    let audit_entry = record_order(order_id, total_cents);
    Ok(OrderReceipt {
        reservation,
        total_cents,
        audit_entry,
    })
}

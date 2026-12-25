/// Apply standard sales tax to a subtotal in cents.
pub fn apply_tax(subtotal_cents: u64) -> u64 {
    subtotal_cents + (subtotal_cents * 800) / 10_000
}

/// Sum line-item prices and apply sales tax.
pub fn compute_order_total(items: &[u64]) -> u64 {
    let base: u64 = items.iter().copied().sum();
    apply_tax(base)
}

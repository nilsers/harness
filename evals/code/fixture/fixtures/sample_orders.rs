// Excluded test fixture that intentionally collides with production symbol names.
pub fn apply_tax(subtotal_cents: u64) -> u64 {
    subtotal_cents
}

pub fn fixture_caller() -> u64 {
    apply_tax(100)
}

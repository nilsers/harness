use code_eval_fixture::checkout::process_order;
use code_eval_fixture::dispatch::{apply_policy, FlatDiscount, PercentDiscount};
use code_eval_fixture::pricing::{apply_tax, compute_order_total};

#[test]
fn applies_default_tax_and_totals() {
    assert_eq!(apply_tax(10_000), 10_800);
    assert_eq!(compute_order_total(&[4_000, 6_000]), 10_800);
}

#[test]
fn applies_discount_policies_dynamically() {
    let flat = FlatDiscount { cents: 500 };
    let pct = PercentDiscount { percent: 10 };
    assert_eq!(apply_policy(&flat, 2_000), 500);
    assert_eq!(apply_policy(&pct, 2_000), 200);
}

#[test]
fn processes_end_to_end_order() {
    let policy = FlatDiscount { cents: 300 };
    let receipt = process_order("ord-1", "sku-9", 2, &[5_000, 5_000], &policy);
    assert!(receipt.is_ok());
    if let Ok(receipt) = receipt {
        assert_eq!(receipt.reservation, "reserved:sku-9:2");
        assert_eq!(receipt.total_cents, 10_500);
        assert_eq!(receipt.audit_entry, "audit:ord-1:10500");
    }
}

pub fn record_order(order_id: &str, total_cents: u64) -> String {
    format!("audit:{order_id}:{total_cents}")
}

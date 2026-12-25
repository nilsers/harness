pub fn reserve_stock(sku: &str, qty: u32) -> Result<String, String> {
    if qty == 0 {
        return Err("quantity must be positive".to_string());
    }
    Ok(format!("reserved:{sku}:{qty}"))
}

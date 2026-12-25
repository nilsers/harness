pub trait DiscountPolicy {
    fn discount_cents(&self, subtotal_cents: u64) -> u64;
}

pub struct FlatDiscount {
    pub cents: u64,
}

impl DiscountPolicy for FlatDiscount {
    fn discount_cents(&self, subtotal_cents: u64) -> u64 {
        self.cents.min(subtotal_cents)
    }
}

pub struct PercentDiscount {
    pub percent: u64,
}

impl DiscountPolicy for PercentDiscount {
    fn discount_cents(&self, subtotal_cents: u64) -> u64 {
        (subtotal_cents * self.percent.min(100)) / 100
    }
}

pub fn apply_policy(policy: &dyn DiscountPolicy, subtotal_cents: u64) -> u64 {
    policy.discount_cents(subtotal_cents)
}

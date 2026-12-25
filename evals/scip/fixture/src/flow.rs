use crate::shapes::Animal;

pub fn leaf_price(units: u32) -> u32 {
    units * 10
}

pub fn compute_bill(units: u32) -> u32 {
    leaf_price(units) + 5
}

pub fn checkout_entry(units: u32) -> u32 {
    compute_bill(units)
}

pub fn announce(animal: &dyn Animal) -> String {
    animal.speak()
}

pub mod big_service {
    pub fn start() -> u32 {
        let a = 1;
        let b = 2;
        a + b
    }

    pub fn stop() -> u32 {
        let c = 3;
        c + 1
    }

    pub fn status() -> &'static str {
        "ok"
    }
}

mod shapes;

use shapes::{Animal, Dog};

struct Greeter {
    name: String,
}

impl Greeter {
    fn greet(&self) -> String {
        format!("hello {}", self.name)
    }
}

fn main() {
    let d = Dog { name: "rex".into() };
    println!("{}", d.speak());
    let g = Greeter { name: "world".into() };
    println!("{}", g.greet());
}

mod alpha;
mod beta;
mod flow;
mod service;

pub fn exercise_extra() {
    let _ = alpha::use_alpha();
    let _ = beta::use_beta();
    let _ = flow::checkout_entry(3);
    let d = Dog { name: "fido".into() };
    let _ = flow::announce(&d);
    let _ = flow::big_service::start();
    let _ = flow::big_service::stop();
    let _ = flow::big_service::status();
    let _ = service::rank_target();
}

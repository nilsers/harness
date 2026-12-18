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

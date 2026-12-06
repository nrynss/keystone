//! `keystone` binary. Commands arrive with later tasks (serve, simulate, bench).

fn main() {
    println!("keystone {}", env!("CARGO_PKG_VERSION"));
}

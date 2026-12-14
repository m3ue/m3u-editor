fn main() {
    println!("cargo::rerun-if-changed=database/schema");
    println!("cargo::rerun-if-changed=database/migrations");
}

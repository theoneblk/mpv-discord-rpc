fn main() {
    println!("cargo:rerun-if-changed=.env");
    println!("cargo:rerun-if-env-changed=DISCORD_APP_ID");
    println!("cargo:rerun-if-env-changed=MPV_SOCKET");

    // Optionally bake defaults from .env (or the build environment) into the binary.
    // Runtime settings always take precedence; missing values are reported at startup.
    dotenvy::dotenv().ok();

    for name in ["DISCORD_APP_ID", "MPV_SOCKET"] {
        if let Ok(value) = std::env::var(name) {
            println!("cargo:rustc-env={name}={value}");
        }
    }
}

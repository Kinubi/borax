use std::path::PathBuf;
use std::{env, fs};

fn main() {
    embuild::espidf::sysenv::output();

    // The chain definition is compiled into the firmware. BORAX_GENESIS names
    // the genesis file; without it the firmware joins the development chain.
    println!("cargo:rerun-if-env-changed=BORAX_GENESIS");
    let genesis = match env::var("BORAX_GENESIS") {
        Ok(path) if !path.is_empty() => {
            println!("cargo:rerun-if-changed={path}");
            fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("could not read BORAX_GENESIS={path}: {error}"))
        }
        _ => String::new(),
    };
    let out = PathBuf::from(env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    fs::write(out.join("genesis.json"), genesis).expect("OUT_DIR is writable");
}

fn main() {
    println!("cargo:rerun-if-changed=guard");
    println!("cargo:rerun-if-changed=speech");
    cc::Build::new().file("guard/snowy-guard.c").opt_level(2).flag("-Wno-format-truncation").compile("snowyguard");
    cc::Build::new().file("speech/speech.c").opt_level(2).flag("-Wno-format-truncation").compile("snowyspeech");
}

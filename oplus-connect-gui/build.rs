fn main() {
    // The translation macro reads the catalogs while compiling the crate.
    println!("cargo::rerun-if-changed=locales");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        build_linux_native();
    }
}

fn build_linux_native() {
    println!("cargo::rerun-if-changed=native/linux/ffmpeg_media.c");
    println!("cargo::rerun-if-changed=native/linux/pipewire_media.c");
    println!("cargo::rerun-if-changed=native/linux/fontconfig_query.c");

    let libs = [
        "libavcodec",
        "libavutil",
        "libswscale",
        "libpipewire-0.3",
        "libspa-0.2",
        "opus",
        "fontconfig",
    ];

    let mut build = cc::Build::new();
    build
        .file("native/linux/ffmpeg_media.c")
        .file("native/linux/pipewire_media.c")
        .file("native/linux/fontconfig_query.c")
        .flag_if_supported("-std=c11")
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        .flag_if_supported("-Wno-unused-parameter");

    let mut probed = Vec::with_capacity(libs.len());
    for lib_name in libs {
        let lib = pkg_config::Config::new()
            .cargo_metadata(false)
            .probe(lib_name)
            .unwrap_or_else(|err| panic!("pkg-config failed to find {lib_name}: {err}"));
        for include in &lib.include_paths {
            build.include(include);
        }
        for (key, val) in &lib.defines {
            build.define(key, val.as_deref());
        }
        probed.push(lib);
    }

    // Emit the static archive before dynamic system libraries so GNU ld resolves symbols cleanly.
    build.compile("oplus_linux_media");

    for lib in probed {
        for path in lib.link_paths {
            println!("cargo::rustc-link-search=native={}", path.display());
        }
        for name in lib.libs {
            println!("cargo::rustc-link-lib={name}");
        }
    }
}

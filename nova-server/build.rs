use std::path::{Path, PathBuf};

// Windows version resources (ProductName "Nova", FileVersion/ProductVersion =
// the workspace version), shared with nova-relay/build.rs.
include!("../build-support/version_rc.rs");

fn main() {
    // Linux: the portable half of the shim (the NVENC session core and its
    // CUDA input) is built into a static archive and linked into nova-server.
    // Every vendor runtime it touches (libcuda, libnvidia-encode) is dlopen'd,
    // never linked, and the C++ runtime is linked statically: CI's
    // `readelf -d` check holds both lines. Everything after this is Windows.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        build_linux_nvenc();
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir      = std::env::var("OUT_DIR").unwrap();
    let out_path     = PathBuf::from(&out_dir);
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let target       = std::env::var("TARGET").unwrap();

    // OUT_DIR = target/{profile}/build/{pkg}-{hash}/out
    // Walk three levels up to reach target/{profile}/
    let profile_dir = out_path
        .parent().unwrap()   // out  → {pkg}-{hash}
        .parent().unwrap()   // {pkg}-{hash} → build
        .parent().unwrap();  // build → {profile}  (target/release or target/debug)

    let dll_dest = profile_dir.join("nova_shim.dll");

    // ── Diagnostic: visible in `cargo build` output ───────────────────────────
    println!("cargo:warning=DLL Path: {:?}", dll_dest);

    // ── Build nova_shim.dll from the C++ shim ─────────────────────────────────
    // Compiles shim sources with cl.exe, links with /DLL via link.exe, then
    // copies nova_shim.dll to target/{profile}/.  The import lib (nova_shim.lib)
    // stays in OUT_DIR so the Rust linker can find it via the search directive
    // below.
    build_shim_dll(&target, &manifest_dir, &out_path, &dll_dest);

    // ── Rust linker directives ────────────────────────────────────────────────
    // Link against the import library produced above (resolves the extern "C"
    // symbols in encoder.rs / audio_shim.cpp at link time; the DLL is loaded at
    // runtime from the exe directory).
    println!("cargo:rustc-link-search=native={}", out_dir);
    println!("cargo:rustc-link-lib=dylib=nova_shim");

    // ole32: CoCreateInstance / CoInitializeEx used by the `windows` crate for
    // WASAPI and WinRT on the Rust side (separate from the DLL's own ole32 use).
    println!("cargo:rustc-link-lib=ole32");

    // ── Rerun triggers ────────────────────────────────────────────────────────
    println!("cargo:rerun-if-changed=shim/shim.cpp");
    println!("cargo:rerun-if-changed=shim/audio_shim.cpp");
    // Missing these meant an edit to either file did NOT rebuild the DLL —
    // cargo saw no reason to re-run this script, so the C++ change was silently
    // left out of nova_shim.dll while `cargo build` reported success. Every
    // source listed in `srcs` needs a line here.
    println!("cargo:rerun-if-changed=shim/recorder.cpp");
    println!("cargo:rerun-if-changed=shim/recorder.h");
    println!("cargo:rerun-if-changed=shim/snapshot.cpp");
    println!("cargo:rerun-if-changed=shim/snapshot.h");
    println!("cargo:rerun-if-changed=shim/NvEncoder/NvEncoder.cpp");
    println!("cargo:rerun-if-changed=shim/NvEncoder/NvEncoderD3D11.cpp");
    println!("cargo:rerun-if-changed=shim/NvEncoder/NvEncoder.h");
    println!("cargo:rerun-if-changed=shim/NvEncoder/NvEncoderD3D11.h");
    // The NVENC session core (Linux port, Phase 3): shared by the D3D11 and CUDA
    // input adapters. nvcuda is loaded at run time by cuda_driver.cpp, never linked.
    println!("cargo:rerun-if-changed=shim/nvenc_session.cpp");
    println!("cargo:rerun-if-changed=shim/nvenc_session.h");
    println!("cargo:rerun-if-changed=shim/encode_requests.cpp");
    println!("cargo:rerun-if-changed=shim/encode_requests.h");
    println!("cargo:rerun-if-changed=shim/cuda_driver.cpp");
    println!("cargo:rerun-if-changed=shim/cuda_driver.h");
    println!("cargo:rerun-if-changed=shim/nvenc_cuda.cpp");
    println!("cargo:rerun-if-changed=shim/nvenc_cuda.h");
    println!("cargo:rerun-if-changed=shim/cuda_kernels_ptx.h");
    println!("cargo:rerun-if-changed=shim/NvEncoder/NvEncoderCuda.cpp");
    println!("cargo:rerun-if-changed=shim/NvEncoder/NvEncoderCuda.h");
    println!("cargo:rerun-if-changed=shim/include/nvEncodeAPI.h");
    println!("cargo:rerun-if-changed=shim/nvencodeapi.def");
    println!("cargo:rerun-if-changed=shim/hwenc.h");
    println!("cargo:rerun-if-changed=shim/amf_encoder.cpp");
    println!("cargo:rerun-if-changed=shim/vpl_encoder.cpp");
    // Vendored, MIT: AMD AMF headers and the Intel libvpl dispatcher.
    println!("cargo:rerun-if-changed=shim/third_party");
    println!("cargo:rerun-if-changed=../build-support/version_rc.rs");

    // ── UAC manifest + app icon (nova-server binary only) ────────────────────
    if std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default() == "msvc" {
        let manifest_path = format!("{manifest_dir}/nova-server.manifest").replace('\\', "/");

        let ico_path  = format!("{manifest_dir}/assets/Nova.ico").replace('\\', "/");
        let icon_line = if Path::new(&format!("{manifest_dir}/assets/Nova.ico")).exists() {
            format!("1 ICON \"{ico_path}\"\n")
        } else {
            String::new()
        };
        println!("cargo:rerun-if-changed=assets/Nova.ico");

        // UAC manifest + icon + version information, in one resource file.
        let res_path = compile_version_resource(
            &target,
            &out_path,
            "nova-server",
            &format!("1 24 \"{manifest_path}\"\n{icon_line}"),
            &VersionInfo {
                file_description: "Nova game-streaming host",
                internal_name: "nova-server",
                original_filename: "nova-server.exe",
                is_dll: false,
            },
            env!("CARGO_PKG_VERSION"),
        );

        println!("cargo:rustc-link-arg-bin=nova-server={}", res_path.display());
        println!("cargo:rerun-if-changed=nova-server.manifest");
    }
}

// ── Linux: the NVENC-on-CUDA half of the shim ──────────────────────────────

/// The shim files that compile on Linux. shim.cpp itself (D3D11, WASAPI,
/// AMF, VPL) stays Windows-only; nvenc_linux.cpp is the Linux C API over the
/// same session core the Windows DLL uses.
const LINUX_NVENC_SRCS: [&str; 8] = [
    "shim/NvEncoder/NvEncoder.cpp",
    "shim/NvEncoder/NvEncoderCuda.cpp",
    "shim/nvenc_session.cpp",
    "shim/encode_requests.cpp",
    "shim/cuda_driver.cpp",
    "shim/nvenc_cuda.cpp",
    "shim/nvenc_linux.cpp",
    // Zero-copy DMA-BUF import (EGL → GL → CUDA), all loaded at run time.
    "shim/egl_dmabuf.cpp",
];

fn build_linux_nvenc() {
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .include("shim")
        .include("shim/include")
        .include("shim/NvEncoder")
        // The vendored SDK headers are not ours to warn about.
        .warnings(false)
        .flag_if_supported("-fvisibility=hidden")
        // The C++ runtime is linked statically below, not as libstdc++.so.
        .cpp_link_stdlib(None);
    for src in LINUX_NVENC_SRCS {
        build.file(src);
    }
    build.compile("nova_nvenc");

    // Static libstdc++ (GCC runtime library exception), so nova-server's
    // NEEDED list stays libpipewire, libopus, libgcc_s, libm, libc. `-bundle`
    // keeps the archive out of the rlib: each final link pulls only the
    // objects the shim needs.
    let compiler = build.get_compiler();
    let out = std::process::Command::new(compiler.path())
        .arg("-print-file-name=libstdc++.a")
        .output()
        .expect("could not ask the C++ compiler where libstdc++.a is");
    let path = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let dir = path
        .parent()
        .filter(|_| path.is_absolute() && path.exists())
        .unwrap_or_else(|| panic!("libstdc++.a not found (the compiler answered {path:?}) — install libstdc++-dev for g++"));
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static:-bundle=stdc++");

    for src in LINUX_NVENC_SRCS {
        println!("cargo:rerun-if-changed={src}");
    }
    for header in [
        "shim/NvEncoder/NvEncoder.h",
        "shim/NvEncoder/NvEncoderCuda.h",
        "shim/nvenc_session.h",
        "shim/encode_requests.h",
        "shim/cuda_driver.h",
        "shim/nvenc_cuda.h",
        "shim/egl_dmabuf.h",
        "shim/cuda_kernels_ptx.h",
        "shim/include/nvEncodeAPI.h",
    ] {
        println!("cargo:rerun-if-changed={header}");
    }
}

// ── C++ shim DLL build ────────────────────────────────────────────────────────

fn build_shim_dll(target: &str, manifest_dir: &str, out_dir: &Path, dll_dest: &Path) {
    let cl = cc::windows_registry::find_tool(target, "cl.exe")
        .expect("cl.exe not found — install Visual Studio C++ Build Tools (v143 or later)");
    let link = cc::windows_registry::find_tool(target, "link.exe")
        .expect("link.exe not found — install Visual Studio C++ Build Tools");
    let lib = cc::windows_registry::find_tool(target, "lib.exe")
        .expect("lib.exe not found — install Visual Studio C++ Build Tools");

    let srcs = [
        "shim/shim.cpp",
        "shim/NvEncoder/NvEncoder.cpp",
        "shim/NvEncoder/NvEncoderD3D11.cpp",
        "shim/NvEncoder/NvEncoderCuda.cpp",
        "shim/nvenc_session.cpp",
        "shim/encode_requests.cpp",
        "shim/cuda_driver.cpp",
        "shim/nvenc_cuda.cpp",
        "shim/audio_shim.cpp",
        // Bug-reporter frame capture and local recording. Both are teed off the
        // existing encode path rather than duplicating it — see each file's
        // header. Neither links anything NVENC-related, so they cannot affect
        // the encoder's link surface (developer rule #1).
        "shim/snapshot.cpp",
        "shim/recorder.cpp",
        // AMD AMF and Intel Quick Sync backends (shim/hwenc.h). Both load their
        // vendor runtime with LoadLibrary at session time; nothing they need is
        // linked here, so they add no import to nova_shim.dll.
        "shim/amf_encoder.cpp",
        "shim/vpl_encoder.cpp",
    ];
    let includes = [
        "shim",
        "shim/NvEncoder",
        "shim/include",
        "shim/third_party/amf/include",
        "shim/third_party/libvpl/api",
    ];

    // ── Step 1: compile each .cpp → .obj ─────────────────────────────────────
    //
    // /MT, the static CRT, on every object (the libvpl ones below too): a
    // fresh Windows install has no Visual C++ Redistributable, and a /MD shim
    // imported MSVCP140/VCRUNTIME140(_1).dll, so Nova could not load at all
    // there. The Rust binaries match it with `+crt-static`
    // (.cargo/config.toml). The shim and the exe then each carry their own
    // CRT and heap, which is safe because nothing allocated on one side of the
    // FFI is ever freed on the other: every export fills caller-owned buffers
    // or hands out Win32/COM handles. Keep it that way. CI fails if any
    // vcruntime/msvcp import comes back.
    let mut objs: Vec<PathBuf> = Vec::new();
    for src in &srcs {
        let stem = Path::new(src)
            .file_stem().unwrap()
            .to_str().unwrap();
        let obj = out_dir.join(format!("{stem}.obj"));

        let mut cmd = cl.to_command();
        cmd.arg("/nologo")
           .arg("/c")          // compile only, no link
           .arg("/std:c++17")
           .arg("/EHsc")       // C++ exception handling
           .arg("/O2")         // optimise
           .arg("/MT")         // STATIC CRT: no vcruntime140/msvcp140 dependency (see below)
           .arg("/DWIN32")
           .arg("/D_WIN32")
           .arg("/DWIN32_LEAN_AND_MEAN");

        for inc in &includes {
            cmd.arg(format!("/I{manifest_dir}/{inc}"));
        }
        cmd.arg(format!("/Fo{}", obj.display()))
           .arg(format!("{manifest_dir}/{src}"));

        println!("cargo:warning=Compiling {src}");
        let status = cmd.status()
            .unwrap_or_else(|e| panic!("Failed to spawn cl.exe for {src}: {e}"));
        assert!(status.success(), "cl.exe failed on {src}");

        objs.push(obj);
    }

    // ── Step 1b: the Intel libvpl dispatcher (vendored, MIT) ─────────────────
    // Compiled from source into nova_shim.dll, exactly as upstream's CMake
    // builds it on Windows (same file list, MFX_DEPRECATED_OFF). It finds the
    // Intel GPU runtime the driver installed and loads it with LoadLibrary, so
    // no Intel SDK is needed to build and no Intel DLL is a link dependency.
    let vpl_srcs = [
        "src/windows/main.cpp",
        "src/windows/mfx_critical_section.cpp",
        "src/windows/mfx_dispatcher.cpp",
        "src/windows/mfx_dispatcher_log.cpp",
        "src/windows/mfx_driver_store_loader.cpp",
        "src/windows/mfx_dxva2_device.cpp",
        "src/windows/mfx_function_table.cpp",
        "src/windows/mfx_library_iterator.cpp",
        "src/windows/mfx_load_dll.cpp",
        "src/windows/mfx_win_reg_key.cpp",
        "src/mfx_dispatcher_vpl.cpp",
        "src/mfx_dispatcher_vpl_loader.cpp",
        "src/mfx_dispatcher_vpl_config.cpp",
        "src/mfx_dispatcher_vpl_lowlatency.cpp",
        "src/mfx_dispatcher_vpl_log.cpp",
        "src/mfx_dispatcher_vpl_msdk.cpp",
        "src/mfx_config_interface/mfx_config_interface.cpp",
        "src/mfx_config_interface/mfx_config_interface_string_api.cpp",
    ];
    let vpl_root = format!("{manifest_dir}/shim/third_party/libvpl");
    for src in &vpl_srcs {
        let stem = Path::new(src).file_stem().unwrap().to_str().unwrap();
        let obj = out_dir.join(format!("libvpl_{stem}.obj"));
        let mut cmd = cl.to_command();
        cmd.arg("/nologo").arg("/c").arg("/std:c++17").arg("/EHsc").arg("/O2").arg("/MT")
           .arg("/W0")                       // third-party code: its warnings are upstream's
           .arg("/DWIN32").arg("/D_WINDOWS")
           .arg("/DMFX_DEPRECATED_OFF")
           .arg(format!("/I{vpl_root}/api"))
           .arg(format!("/I{vpl_root}/libvpl"))
           .arg(format!("/Fo{}", obj.display()))
           .arg(format!("{vpl_root}/libvpl/{src}"));
        let status = cmd.status()
            .unwrap_or_else(|e| panic!("Failed to spawn cl.exe for libvpl {src}: {e}"));
        assert!(status.success(), "cl.exe failed on libvpl {src}");
        objs.push(obj);
    }

    // Version information (ProductName "Nova", the workspace version) — a
    // compiled resource, not a library, so it adds nothing to the NVENC link
    // surface (developer rule #1).
    let shim_res = compile_version_resource(
        target,
        out_dir,
        "nova_shim",
        "",
        &VersionInfo {
            file_description: "Nova capture, NVENC encode and audio shim",
            internal_name: "nova_shim",
            original_filename: "nova_shim.dll",
            is_dll: true,
        },
        env!("CARGO_PKG_VERSION"),
    );

    // NVENC import library, generated from shim/nvencodeapi.def rather than
    // taken from the Video Codec SDK, so the build needs only this repository
    // and Visual Studio. It names exactly the two functions NvEncoder.cpp calls
    // in nvEncodeAPI64.dll — the same imports the SDK's library gave
    // (developer rule #1: nothing new reaches the NVENC link).
    let nvenc_lib = out_dir.join("nvencodeapi.lib");
    let machine = if target.starts_with("aarch64") { "ARM64" } else { "X64" };
    let status = lib.to_command()
        .arg("/nologo")
        .arg(format!("/DEF:{manifest_dir}/shim/nvencodeapi.def"))
        .arg(format!("/MACHINE:{machine}"))
        .arg(format!("/OUT:{}", nvenc_lib.display()))
        .status()
        .expect("Failed to spawn lib.exe");
    assert!(status.success(), "lib.exe failed to build nvencodeapi.lib from shim/nvencodeapi.def");

    // ── Step 2: link .objs → nova_shim.dll  +  nova_shim.lib (import lib) ───
    let dll_in_out = out_dir.join("nova_shim.dll");
    let implib     = out_dir.join("nova_shim.lib");

    let mut cmd = link.to_command();
    cmd.arg("/nologo")
       .arg("/DLL")
       .arg(format!("/OUT:{}", dll_in_out.display()))
       .arg(format!("/IMPLIB:{}", implib.display()))
       // Windows SDK + MSVC CRT libs come from the env set by find_tool.
       // NVENC: import lib for nvEncodeAPI64.dll (ships with the NVIDIA
       // driver), generated above.
       .arg(&nvenc_lib)
       // DELAY-loaded: nvEncodeAPI64.dll only exists where an NVIDIA driver
       // is installed, and a static import would stop nova_shim.dll (and so
       // Nova) from loading at all on an AMD- or Intel-only PC. The shim asks
       // NvencRuntimeAvailable() before its first NVENC call; on an NVIDIA PC
       // the DLL resolves at that first call, exactly as before.
       .arg("/DELAYLOAD:nvEncodeAPI64.dll")
       .arg("delayimp.lib")
       // Registry + DXGI enumeration used by the libvpl dispatcher.
       .arg("advapi32.lib")
       // D3D / DXGI / compiler
       .arg("d3d11.lib")
       .arg("dxgi.lib")
       .arg("d3dcompiler.lib")
       // COM
       .arg("ole32.lib")
       // WIC, for the bug reporter's PNG encode (shim/snapshot.cpp). Listed
       // here as well as in that file's #pragma comment so the link surface is
       // readable from one place — a duplicate /DEFAULTLIB is a no-op.
       .arg("windowscodecs.lib");

    for obj in &objs {
        cmd.arg(obj);
    }
    cmd.arg(&shim_res);

    println!("cargo:warning=Linking nova_shim.dll");
    let status = cmd.status()
        .expect("Failed to spawn link.exe");
    assert!(status.success(), "link.exe failed to produce nova_shim.dll");

    // ── Step 3: copy DLL to target/{profile}/ ────────────────────────────────
    if let Some(parent) = dll_dest.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::copy(&dll_in_out, dll_dest)
        .unwrap_or_else(|e| panic!("Failed to copy nova_shim.dll → {dll_dest:?}: {e}"));

    println!("cargo:warning=nova_shim.dll deployed to {:?}", dll_dest);
}

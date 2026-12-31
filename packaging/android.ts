// Builds the Android app (arm64) into target/dist/Niuma-<version>-android-arm64.apk.
//
//     bun packaging/android.ts [--debug] [--run]
//
// Needs the Android SDK and NDK ($ANDROID_HOME), a JDK and Python 3.11+.
// $ANDROID_KEYSTORE and $ANDROID_KEYSTORE_PASSWORD sign the APK with the
// release key; without them it gets this machine's debug key. Android updates
// an app only from a package signed with the same key. --run installs and opens
// the app on the connected device.
//
// Follows brayer's tools/gallery.ts: compare the two when brayer is updated.

import { $ } from "bun";
import { cp, mkdir, rm } from "node:fs/promises";
import { basename, dirname, join } from "node:path";

type Package = { name: string; version: string; manifest_path: string };

const root = dirname(import.meta.dir);
$.cwd(root);

const flags = process.argv.slice(2);
const unknown = flags.filter(flag => !["--debug", "--run"].includes(flag));
if (unknown.length > 0) throw new Error(`unknown argument ${unknown.join(" ")}`);
const debug = flags.includes("--debug");

const sdk = process.env.ANDROID_HOME;
if (!sdk) throw new Error("ANDROID_HOME is not set");
const triple = "aarch64-linux-android";
const api = "28";

const metadata: { packages: Package[]; target_directory: string } =
    await $`cargo metadata --format-version 1 --locked`.quiet().json();
const target = metadata.target_directory;

function crate(name: string): Package {
    const found = metadata.packages.find(p => p.name === name);
    if (!found) throw new Error(`${name} is not in Cargo.lock`);
    return found;
}

/** The newest version directory in `dir`. */
async function newest(dir: string): Promise<string> {
    const names = (await $`ls ${dir}`.text()).split("\n").filter(name => /\d/.test(name));
    const last = names.sort(new Intl.Collator("en", { numeric: true }).compare).at(-1);
    if (!last) throw new Error(`${dir} is empty: install it with sdkmanager`);
    return join(dir, last);
}

/** Downloads `url` once, checking it against its pinned checksum. */
async function fetchPinned(url: string, sha256: string): Promise<string> {
    const path = join(target, "android/deps", basename(url));
    const file = Bun.file(path);
    const cached = await file.exists();
    const bytes = cached ? await file.bytes() : await (await fetch(url)).bytes();
    const actual = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
    if (actual !== sha256) throw new Error(`${url} has SHA-256 ${actual}, not ${sha256}`);
    if (!cached) await Bun.write(path, bytes);
    return path;
}

/** A Python with tomllib (3.11+), which the framework's resource script needs. */
async function python(): Promise<string> {
    for (const bin of ["python3", "python3.14", "python3.13", "python3.12", "python3.11"]) {
        if ((await $`${bin} -c ${"import tomllib"}`.quiet().nothrow()).exitCode === 0) return bin;
    }
    throw new Error("the Android build needs Python 3.11 or newer");
}

/** The arguments that have apksigner use the release key, else the debug key. */
async function signingKey(): Promise<string[]> {
    const release = process.env.ANDROID_KEYSTORE;
    if (release) {
        if (!process.env.ANDROID_KEYSTORE_PASSWORD) throw new Error("ANDROID_KEYSTORE_PASSWORD is not set");
        return ["--ks", release, "--ks-pass", "env:ANDROID_KEYSTORE_PASSWORD"];
    }
    console.warn("ANDROID_KEYSTORE is not set: signing with the debug key");
    const keystore = join(process.env.HOME ?? "", ".android/debug.keystore");
    if (!(await Bun.file(keystore).exists())) {
        await mkdir(dirname(keystore), { recursive: true });
        await $`keytool -genkeypair -keystore ${keystore} -storepass android -keypass android -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 -dname ${"CN=Android Debug,O=Android,C=US"}`;
    }
    return ["--ks", keystore, "--ks-pass", "pass:android"];
}

const key = await signingKey();

const ndk = process.env.ANDROID_NDK_HOME ?? (await newest(join(sdk, "ndk")));
const host = process.platform === "darwin" ? "darwin-x86_64" : "linux-x86_64";
const llvm = join(ndk, "toolchains/llvm/prebuilt", host);
const clang = join(llvm, "bin", `${triple}${api}-clang`);
await $`rustup target add ${triple}`.quiet();
// Devices with 16 KB pages load only libraries aligned to them.
await $`cargo rustc --locked -p niuma --lib --crate-type cdylib --target ${triple} ${debug ? [] : ["--release"]} -- -C link-arg=-Wl,-z,max-page-size=16384`.env(
    {
        ...process.env,
        CC_aarch64_linux_android: clang,
        CXX_aarch64_linux_android: `${clang}++`,
        AR_aarch64_linux_android: join(llvm, "bin/llvm-ar"),
        CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER: clang,
    },
);

const tools = await newest(join(sdk, "build-tools"));
const jar = join(await newest(join(sdk, "platforms")), "android.jar");
const work = join(target, "android/work");
await rm(work, { recursive: true, force: true });
const res = join(work, "res");
const gen = join(work, "gen");
const classes = join(work, "classes");
const apk = join(work, "apk");
const lib = join(apk, "lib/arm64-v8a");
for (const dir of [gen, classes, lib]) await mkdir(dir, { recursive: true });

// The framework's activity, with the strings and tables it reads. Its scripts
// and pins are those of tools/android/build.sh in the same checkout.
const framework = join(dirname(crate("stencil-platform").manifest_path), "../..");
const verifier = crate("rustls-platform-verifier-android").version;
if (verifier !== "0.2.0") throw new Error(`pin the Java part of rustls-platform-verifier ${verifier}`);
const aar = await fetchPinned(
    `https://raw.githubusercontent.com/rustls/rustls-platform-verifier/maven-archive/android-release-support/maven/org/rustls/rustls-platform-verifier/${verifier}/rustls-platform-verifier-${verifier}.aar`,
    "aa021794230fbc2f0be355999e2cf67398dd563de066a2e17001ffbd0b69101b",
);
const kotlin = await fetchPinned(
    "https://repo.maven.apache.org/maven2/org/jetbrains/kotlin/kotlin-stdlib/2.2.10/kotlin-stdlib-2.2.10.jar",
    "9c67cc79efd6b9215b49d2a4308f5f3433537376c7c88e89bdd6729bd096e61a",
);
const r8 = await fetchPinned(
    "https://dl.google.com/dl/android/maven2/com/android/tools/r8/8.10.21/r8-8.10.21.jar",
    "bbdf3f6431af895d72a5f4bed6fbdde2b43241ec98b36992c554ce4a6dd7892b",
);
await $`unzip -q ${aar} classes.jar ${"res/*"} -d ${work}`;
await cp(join(root, "packaging/android/res"), res, { recursive: true });
await mkdir(join(res, "drawable-nodpi"), { recursive: true });
await cp(join(root, "assets/icon/png/niuma-512.png"), join(res, "drawable-nodpi/logo.png"));
await $`${await python()} ${join(framework, "tools/android/notification-resources.py")} ${res}`;
await $`bash ${join(framework, "tools/android/file-media.sh")} ${gen}`
    .cwd(framework)
    .env({ ...process.env, CARGO_TARGET_DIR: join(target, "android/framework") });

const { version } = crate("niuma");
const [major = 0, minor = 0, patch = 0] = version.split(/[-+]/)[0]!.split(".").map(Number);
const manifest = join(work, "AndroidManifest.xml");
const template = await Bun.file(join(root, "packaging/android/AndroidManifest.xml")).text();
await Bun.write(
    manifest,
    template
        .replaceAll("@VERSION@", version)
        .replaceAll("@VERSION_CODE@", String(major * 10_000 + minor * 100 + patch)),
);

const resources = join(work, "res.zip");
const unsigned = join(work, "unsigned.apk");
const aligned = join(work, "aligned.apk");
const aapt2 = join(tools, "aapt2");
await $`${aapt2} compile --dir ${res} -o ${resources}`;
await $`${aapt2} link -o ${unsigned} -I ${jar} --manifest ${manifest} --java ${gen} --custom-package so.stencil.platform ${debug ? ["--debug-mode"] : []} ${resources}`;

const java = [
    ...new Bun.Glob("**/*.java").scanSync({ cwd: join(framework, "lib/platform/src/android/java"), absolute: true }),
    ...new Bun.Glob("**/*.java").scanSync({ cwd: gen, absolute: true }),
];
const boot = `${jar}:${join(tools, "core-lambda-stubs.jar")}`;
await $`javac -nowarn -encoding UTF-8 -source 8 -target 8 -bootclasspath ${boot} -d ${classes} ${java}`.quiet();
const activity = join(work, "platform.jar");
await $`jar cf ${activity} -C ${classes} .`;
await $`java -cp ${r8} com.android.tools.r8.D8 --release --min-api ${api} --lib ${jar} --output ${apk} ${activity} ${join(work, "classes.jar")} ${kotlin}`;

const so = join(lib, "libniuma.so");
const built = join(target, triple, debug ? "debug" : "release", "libniuma.so");
await $`${join(llvm, "bin/llvm-strip")} --strip-all -o ${so} ${built}`;
if ((await $`${join(llvm, "bin/llvm-readelf")} -d ${so}`.text()).includes("libc++_shared.so")) {
    await cp(join(llvm, "sysroot/usr/lib", triple, "libc++_shared.so"), join(lib, "libc++_shared.so"));
}
// Libraries are loaded from the APK itself, so they stay uncompressed.
await $`zip -q -r -0 ${unsigned} lib`.cwd(apk);
await $`zip -q ${unsigned} classes.dex`.cwd(apk);

const dist = join(target, "dist");
await mkdir(dist, { recursive: true });
const signed = join(dist, `Niuma-${version}-android-arm64${debug ? "-debug" : ""}.apk`);
await $`${join(tools, "zipalign")} -f -P 16 4 ${unsigned} ${aligned}`;
await $`${join(tools, "apksigner")} sign ${key} --v4-signing-enabled false --out ${signed} ${aligned}`;
await $`${join(tools, "apksigner")} verify --print-certs ${signed}`;
console.log(signed);

if (flags.includes("--run")) {
    const adb = join(sdk, "platform-tools/adb");
    await $`${adb} install -r ${signed}`;
    await $`${adb} shell am start -S -n com.zerxlab.niuma/so.stencil.platform.StencilActivity`;
}

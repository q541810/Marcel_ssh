import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val abi = providers.gradleProperty("marcelLinuxAbi").get()
require(abi in listOf("x86_64", "arm64-v8a"))
val keys = Properties().apply {
    val f = rootProject.file("app/key.properties")
    if (f.exists()) f.inputStream().use { load(it) }
}
// Separate output trees also prevent Gradle from reusing an APK for another CPU.
layout.buildDirectory.set(file("build/$abi"))
val generated = layout.buildDirectory.dir("payload")
val icons = layout.buildDirectory.dir("generated/icons")
val wire = file("../linux-protocol/LinuxProtocol.kt").readText()
fun protocol(name: String) = Regex("const val $name = ([0-9]+)").find(wire)!!.groupValues[1]
val componentVersion = file("Cargo.toml").useLines { lines ->
    lines.first { it.startsWith("version = ") }.substringAfter('"').substringBefore('"')
}

android {
    namespace = "com.marcel.ssh.linux"
    compileSdk = 36
    defaultConfig {
        applicationId = "com.marcel.ssh.linux"
        minSdk = 24
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        // Only this separate UID runs ELF binaries from the mutable guest.
        // Android 10 removed that ability for applications targeting API 29+.
        // This standalone APK is distributed outside Google Play.
        //noinspection ExpiredTargetSdkVersion
        targetSdk = 28
        versionCode = 3
        versionName = componentVersion
        manifestPlaceholders["minProtocol"] = protocol("MIN")
        manifestPlaceholders["maxProtocol"] = protocol("MAX")
        ndk { abiFilters += abi }
    }
    signingConfigs {
        create("release") {
            if (keys.getProperty("storeFile") != null) {
                storeFile = rootProject.file("app").resolve(keys.getProperty("storeFile"))
                storePassword = keys.getProperty("storePassword")
                keyAlias = keys.getProperty("keyAlias")
                keyPassword = keys.getProperty("keyPassword")
            }
        }
    }
    buildTypes {
        getByName("release") {
            if (keys.getProperty("storeFile") != null) signingConfig = signingConfigs.getByName("release")
        }
    }
    packaging {
        jniLibs.useLegacyPackaging = true
        // The PRoot launcher and loader are PIE executables, not shared libraries.
        jniLibs.keepDebugSymbols.add("**/libproot*.so")
    }
    sourceSets.getByName("main") {
        java.srcDir("../linux-protocol")
        res.srcDir(icons)
        jniLibs.srcDir(generated.map { it.dir("jniLibs") })
        assets.srcDir(generated.map { it.dir("assets") })
    }
    androidResources { noCompress += "img" }
    buildFeatures { buildConfig = true }
    kotlinOptions { jvmTarget = "1.8" }
}

dependencies {
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
    androidTestImplementation("androidx.test:runner:1.7.0")
}

val linuxPayload by tasks.registering(Exec::class) {
    inputs.files(fileTree("src") { include("**/*.rs") }, "Cargo.lock", "Cargo.toml", "assemble.py")
    inputs.property("abi", abi)
    outputs.dir(generated)
    commandLine(System.getenv("PYTHON") ?: if (System.getProperty("os.name").startsWith("Windows")) "python" else "python3",
        "assemble.py", abi, generated.get().asFile.absolutePath)
}
val linuxIcons by tasks.registering(Sync::class) {
    from("../app/src/main/res") {
        include("mipmap-*/ic_launcher.*", "mipmap-*/ic_launcher_foreground.*", "values/ic_launcher_background.xml")
    }
    into(icons)
}
tasks.named("preBuild") { dependsOn(linuxPayload, linuxIcons) }

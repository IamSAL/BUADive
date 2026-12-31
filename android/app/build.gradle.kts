plugins {
    id("com.android.application")
}

val (major, minor, patch) = providers.fileContents(rootProject.layout.projectDirectory.file("../Cargo.toml"))
    .asText.get()
    .let { Regex("""(?m)^version = "(\d+)\.(\d+)\.(\d+)"""").find(it)!!.destructured }

// The number of commits up to the last change of this app, so the Mac app's build is on the same scale.
val build = providers.exec {
    workingDir = rootProject.projectDir
    commandLine("sh", "-c", "git rev-list --count \"$(git log -1 --format=%H -- .)\"")
}.standardOutput.asText.get().trim().toInt()

android {
    namespace = "com.buadive.phone"
    compileSdk = 37
    buildToolsVersion = "37.0.0"

    defaultConfig {
        applicationId = "com.buadive.phone"
        minSdk = 29
        // From 37 on, Android asks for the local network, and counts the Mac as part of it even over Tailscale.
        targetSdk = 36
        // Above every one from before there were builds.
        versionCode = 5_000_000 + build
        versionName = "$major.$minor.$patch"
        buildConfigField("int", "BUILD", "$build")
    }
    buildFeatures {
        buildConfig = true
    }
    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    sourceSets["main"].assets.directories.add("../../assets/fonts")
    lint {
        abortOnError = true
    }
}

dependencies {
    implementation("androidx.activity:activity:1.13.1")
    implementation("androidx.core:core-ktx:1.20.0")
    implementation("androidx.camera:camera-camera2:1.7.0")
    implementation("androidx.camera:camera-lifecycle:1.7.0")
    implementation("androidx.camera:camera-view:1.7.0")
    implementation("com.google.zxing:core:3.6.0")
    implementation("com.squareup.okhttp3:okhttp:5.5.1")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20261213")
}

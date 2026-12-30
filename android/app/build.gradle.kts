plugins {
    id("com.android.application")
}

val (major, minor, patch) = providers.fileContents(rootProject.layout.projectDirectory.file("../Cargo.toml"))
    .asText.get()
    .let { Regex("""(?m)^version = "(\d+)\.(\d+)\.(\d+)"""").find(it)!!.destructured }

android {
    namespace = "com.buadive.phone"
    compileSdk = 37
    buildToolsVersion = "37.0.0"

    defaultConfig {
        applicationId = "com.buadive.phone"
        minSdk = 29
        // From 37 on, Android asks for the local network, and counts the Mac as part of it even over Tailscale.
        targetSdk = 36
        versionCode = major.toInt() * 1_000_000 + minor.toInt() * 1_000 + patch.toInt()
        versionName = "$major.$minor.$patch"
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

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "labs.ozma.android"
    compileSdk = 35

    defaultConfig {
        applicationId = "labs.ozma.android"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"

        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        }
    }

    flavorDimensions += "distribution"
    productFlavors {
        create("foss") {
            dimension = "distribution"
            applicationIdSuffix = ".foss"
            buildConfigField("boolean", "PLAY_INTEGRITY_ENABLED", "false")
        }
        create("play") {
            dimension = "distribution"
            buildConfigField("boolean", "PLAY_INTEGRITY_ENABLED", "true")
        }
    }

    signingConfigs {
        create("release") {
            val keystorePath = System.getenv("OZMA_KEYSTORE_PATH")
            if (!keystorePath.isNullOrBlank()) {
                storeFile = file(keystorePath)
                storePassword = System.getenv("OZMA_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("OZMA_KEY_ALIAS")
                keyPassword = System.getenv("OZMA_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            val hasReleaseKeystore = !System.getenv("OZMA_KEYSTORE_PATH").isNullOrBlank()
            signingConfig = if (hasReleaseKeystore) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
        debug {
            isMinifyEnabled = false
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
        isCoreLibraryDesugaringEnabled = true
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    packaging {
        resources {
            excludes += "/META-INF/{AL2.0,LGPL2.1}"
        }
    }

    testOptions {
        unitTests.isReturnDefaultValues = true
        unitTests.all {
            // Cross-language crypto vectors live at the repository root so the
            // Python reference, Rust crates and Android tests consume the same
            // bytes instead of maintaining separate copies.
            it.systemProperty(
                "ozma.crypto.fixtures",
                rootProject.projectDir.parentFile.resolve("tests/fixtures/crypto").absolutePath,
            )
        }
    }
}

dependencies {
    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.1.2")

    implementation(platform("androidx.compose:compose-bom:2024.10.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")

    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.fragment:fragment-ktx:1.8.5")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.navigation:navigation-compose:2.8.4")
    implementation("androidx.biometric:biometric:1.1.0")

    // CameraX for QR onboarding
    implementation("androidx.camera:camera-core:1.4.0")
    implementation("androidx.camera:camera-camera2:1.4.0")
    implementation("androidx.camera:camera-lifecycle:1.4.0")
    implementation("androidx.camera:camera-view:1.4.0")

    // ZXing core (Apache-2.0) for FOSS-compatible QR decoding
    implementation("com.google.zxing:core:3.5.3")

    // WorkManager for day-15 certificate renewal & expiry alerts
    implementation("androidx.work:work-runtime-ktx:2.10.0")

    // OkHttp for controller mTLS REST API
    implementation("com.squareup.okhttp3:okhttp:4.12.0")

    // WireGuard GoBackend tunnel
    implementation("com.wireguard.android:tunnel:1.0.20230706")

    // Play Integrity (play flavor only; foss flavor has zero Google Play dependencies)
    "playImplementation"("com.google.android.play:integrity:1.4.0")

    // JVM unit testing
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303")
    testImplementation("com.google.zxing:core:3.5.3")
    testImplementation("org.bouncycastle:bcpkix-jdk18on:1.77")
    debugImplementation("androidx.compose.ui:ui-tooling")
}

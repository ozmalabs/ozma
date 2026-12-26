plugins {
    id("com.android.application") version "8.7.2"
    id("org.jetbrains.kotlin.android") version "2.0.21"
    id("org.jetbrains.kotlin.plugin.compose") version "2.0.21"
}

android {
    namespace = "labs.ozma.libraryfixture"
    compileSdk = 35
    defaultConfig {
        applicationId = "labs.ozma.libraryfixture"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "1-test"
    }
    // Local review builds must stay unsigned. Hosted emulator runners can
    // explicitly opt into AGP's disposable debug signing for this fixture only.
    buildTypes {
        debug {
            if (providers.gradleProperty("emulatorDebugSigning").orNull != "true") signingConfig = null
        }
    }
    buildFeatures { compose = true }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2024.10.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.9.3")
    // Match the Android project's resolved AndroidX versions in offline builds.
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.core:core-ktx:1.15.0")
    constraints {
        implementation("androidx.tracing:tracing:1.2.0")
        implementation("org.jetbrains.kotlin:kotlin-stdlib-jdk8:1.9.20")
    }
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303")
}

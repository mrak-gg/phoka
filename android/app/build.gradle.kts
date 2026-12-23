plugins { id("com.android.application") }

android {
    namespace = "dev.phoka"
    compileSdk = 37
    defaultConfig {
        applicationId = "dev.phoka"
        minSdk = 29
        // 37 would add a runtime permission for LAN sockets.
        targetSdk = 36
        // Keep in step with APK_VERSION in desktop/phoka/src/adb.rs.
        versionCode = 5
        versionName = "0.4.2"
    }
    signingConfigs {
        create("release") {
            // From ~/.gradle/gradle.properties. Without them only the release build fails.
            storeFile = providers.gradleProperty("phokaKeystore").orNull?.let(::file)
            storePassword = providers.gradleProperty("phokaKeystorePassword").orNull
            keyPassword = storePassword
            keyAlias = "phoka"
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("release")
        }
    }
}

dependencies { testImplementation("junit:junit:4.13.2") }

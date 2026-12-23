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
        versionCode = 3
        versionName = "0.3.0"
    }
    buildTypes {
        release {
            isMinifyEnabled = false
            // shortcut: signed with this machine's debug key, make a real key before distributing the APK.
            signingConfig = signingConfigs.getByName("debug")
        }
    }
}

dependencies { testImplementation("junit:junit:4.13.2") }

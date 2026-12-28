# Phoka

Use an Android phone (Android 10 or newer) or an iPhone (iOS 16 or newer) as a webcam on Windows 11 and Linux, controlled entirely from the PC.

- `android/`: Kotlin app. Camera2 into the hardware H.264 encoder, no dependencies.
- `ios/`: Swift app. AVFoundation into the hardware H.264 encoder, no dependencies.
- `desktop/phoka`: the Rust app (egui). Connects, decodes, adjusts and feeds the virtual camera.
- `desktop/vcam`: the Windows camera, a Media Foundation source DLL embedded in `phoka.exe`.
- `desktop/frame`: pixel code shared by the two.

## Windows 11

1. Run `Phoka-Setup-<version>.exe` from the releases page. It is unsigned, so SmartScreen will ask: **More info**, then **Run anyway**. It also installs the virtual camera.
2. Phoka looks for new releases on GitHub when it starts and once a day. Press **Update** when it shows one. This replaces the PC app only: the phone app is updated from the same release, or by Phoka over USB. Version 0.4.2 and older cannot do this yet, so run the newer setup over them once. If the phone still has app version 0.3.0, uninstall it there once: newer ones are signed with another key. Then pair again.
3. Put the APK from the same release on the phone, open it to install, and start Phoka there. (With USB debugging on, Phoka can also install it by cable.)
4. With both on the same network Phoka finds the phone. Type the code the phone shows, once.
5. Pick **Phoka Camera** in your video app. It exists while Phoka is running.

Under **Connection** you can start Phoka with Windows. Closing the window keeps it in the tray, where the phone's camera only runs while an app uses it (it takes about two seconds to come back). Quit from the tray icon.

If Phoka stops with an error, the details are in `%APPDATA%\phoka\crash.txt`.

If the picture does not arrive, run `"C:\Program Files\Phoka\phoka-check.exe"` in a terminal while Phoka is open. It reads the camera like a video app would and prints what it gets.

To uninstall, use Windows' **Installed apps**.

## iPhone

The PC side is the same as for Android, with these differences:

- Wi-Fi only. Allow **Camera** and **Local Network** when asked, then type the code on the PC.
- Phoka must stay open on the phone. iOS turns the camera off when the phone locks or another app is in front, so Phoka keeps the screen on, and dark while streaming.
- If the PC does not find the phone, type the address the phone shows under **Connection**.
- iOS has no controls for noise reduction, sharpening, flicker or effects, and does not tell the temperature, so the PC shows 0 °C.

Each release has an unsigned `Phoka-<version>.ipa`, which GitHub Actions builds and adds when the release is published. Raise `MARKETING_VERSION` and `CURRENT_PROJECT_VERSION` in `ios/Phoka.xcodeproj` first. `ios/build-ipa.sh` makes the same file as `dist/Phoka.ipa` (needs a Mac with Xcode 16 or newer). Install it with a sideloading tool such as AltStore or Sideloadly, which signs it with your Apple ID. Or open `ios/Phoka.xcodeproj`, pick your team under **Signing & Capabilities** and press Run. With a free Apple ID the app has to be installed again every 7 days.

## Arch

    sudo pacman -Syu --needed ffmpeg android-tools linux-headers v4l2loopback-dkms
    echo 'options v4l2loopback card_label=Phoka exclusive_caps=1' | sudo tee /etc/modprobe.d/phoka.conf
    echo v4l2loopback | sudo tee /etc/modules-load.d/phoka.conf
    reboot

Then run `dist/phoka`.

## Video decoding

Under **Connection**, **Decode on** picks what unpacks the phone's video. **Auto** uses the graphics card and goes back to the CPU if that fails or adds delay; **In use now** shows the result. On Linux the graphics card needs a VA-API driver (`intel-media-driver` for Intel, `mesa` for AMD).

## Wi-Fi

Type the code shown in the phone app once, or connect once by USB. The stream is encrypted with that code.
Phoka must have been opened on the phone since it was last restarted; after that the screen may be off. While streaming over Wi-Fi it keeps the screen on but dark, because Android slows the radio down otherwise.

For the least delay: use the router's 5 or 6 GHz network on the phone, use 60 fps where the phone has it (the camera's own delay halves), connect the PC by Ethernet or 5 GHz if you can, and keep other downloads off that network.
The header shows the measured delay from camera to PC. If the network stalls, Phoka skips frames and lowers quality instead of falling behind.

## Build

    (cd android && ./gradlew :app:assembleRelease)   # first: the desktop app embeds the APK (dist/phoka.apk is a copy)
    ./build-windows.sh                               # dist/phoka.exe, dist/phoka-check.exe, dist/Phoka-Setup-<version>.exe
    (cd desktop && cargo build --release)            # target/release/phoka

The release APK needs a signing key: `phokaKeystore` (path, key alias `phoka`) and `phokaKeystorePassword` in `~/.gradle/gradle.properties`. Keep a backup of both. Without the same key, phones refuse the update.

The updater needs `Phoka-Setup-<version>.exe` attached to a GitHub release tagged `v<version>`. Attach it before publishing.

Install `nasm` first (`sudo pacman -S nasm`): without it video decoding is much slower. If you built without it, run `cargo clean -p openh264-sys2 -p phoka --release` and build again. When changing the Android app, raise `versionCode` in `android/app/build.gradle.kts` and `APK_VERSION` in `desktop/phoka/src/adb.rs` together.

## Test

    (cd android && ./gradlew :app:testDebugUnitTest)
    ios/test.sh   # iPhone app's protocol, pacing and encoder, on any Mac
    cd desktop
    cargo test --release                                            # no hardware needed
    cargo test --release -- --ignored --nocapture --test-threads=1  # real phone on USB and Wi-Fi
    cargo test --release phone_delay -- --ignored --nocapture       # delay per second over Wi-Fi

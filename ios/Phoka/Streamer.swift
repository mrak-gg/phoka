import AVFoundation
import UIKit

/// Sent by the PC whole on every change. Field names match CameraSettings in desktop/phoka/src/model.rs.
/// Noise reduction, sharpening, flicker and effects are left out: iOS has no controls for them.
struct CameraSettings: Decodable {
    var camera: String
    var width, height, fps, bitrate: Int
    var lowLightFps: Bool
    var zoom: Double
    var torch: Int
    var autoExposure, exposureLock: Bool
    var ev, iso: Int
    var exposureNs: Int64
    var autoFocus: Bool
    var focus: Double
    var meterPoint: [Double]?
    var whiteBalance: Int
    var whiteBalanceLock: Bool
    var stabilization: Int
}

/// What the PC builds its whole UI from. Matches Camera in model.rs.
struct CameraInfo: Encodable {
    struct Size: Encodable {
        var w, h: Int
        var fps: [Int]
    }

    var id: String
    var front: Bool
    var focalMm: Int
    var sizes: [Size]
    var zoom: [Double]
    var ev: [Int]
    var evStep: Double
    var iso: [Int]?
    var exposureNs: [Int64]?
    var minFocus: Double
    var torchLevels: Int
    var whiteBalance, stabilization: [Int]
    var noiseReduction: [Int] = [], sharpening: [Int] = [], antibanding: [Int] = [], effect: [Int] = []
}

struct Live: Encodable {
    var iso = 0
    var exposureNs: Int64 = 0
    var focus = 0.0
}

private let evStep = 1.0 / 3
private let torchLevels = 10
/// Android's white balance mode numbers, which the PC uses, as colour temperatures.
private let temperatures: [Int: Float] = [2: 2850, 3: 4200, 5: 5500, 6: 6500, 8: 7500]

/// AVFoundation into the hardware H.264 encoder. Everything runs on one queue.
final class Streamer: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate, @unchecked Sendable {
    private struct Key: Equatable {
        var camera: String
        var width, height, fps, stabilization: Int
    }

    private let queue = DispatchQueue(label: "camera", qos: .userInteractive)
    private let onVideo: (Bool, UInt64, Data) -> Void
    private let onError: (String?) -> Void

    private var want: CameraSettings?
    private var applied: CameraSettings?
    private var running: Key?
    private var generation = 0
    private var session: AVCaptureSession?
    private var device: AVCaptureDevice?
    private var encoder: Encoder?
    private var observers: [NSObjectProtocol] = []
    private var bitrate = 0
    private var paused = false
    private var frames = 0

    private let lock = NSLock()
    private var latest = Live()
    private var horizon: (() -> Int?)?

    /// Latest exposure values, shown on the PC.
    var live: Live { lock.withLock { latest } }

    /// Clockwise turn that makes the frame upright. Nil if the camera is closed or iOS is too old to tell.
    var rotation: Int? { lock.withLock { horizon }?() }

    /// Whether the open camera faces the user.
    var front: Bool { lock.withLock { facesUser } }
    private var facesUser = false

    init(onVideo: @escaping (Bool, UInt64, Data) -> Void, onError: @escaping (String?) -> Void) {
        self.onVideo = onVideo
        self.onError = onError
    }

    func apply(_ settings: CameraSettings) {
        queue.async { [self] in
            want = settings
            applyWanted()
        }
    }

    /// Follow the network: change quality, or skip camera frames before they are encoded.
    func adapt(_ rate: Int, _ pause: Bool) {
        queue.async { [self] in
            paused = pause
            guard let encoder, rate != bitrate else { return }
            encoder.setBitrate(rate)
            bitrate = rate
        }
    }

    func requestKeyframe() {
        queue.async { [self] in encoder?.requestKeyframe() }
    }

    func release() {
        queue.async { [self] in
            want = nil
            close()
        }
    }

    private func applyWanted() {
        guard let s = want else { return }
        let key = Key(camera: s.camera, width: s.width, height: s.height, fps: s.fps, stabilization: s.stabilization)
        do {
            if key != running { try open(key, s) }
            try update(s)
        } catch {
            fail((error as? LinkError)?.description ?? error.localizedDescription)
        }
    }

    /// Report, tear down, and retry while a PC still wants video.
    private func fail(_ message: String) {
        NSLog("camera: %@", message)
        close()
        onError(message)
        let gen = generation
        queue.asyncAfter(deadline: .now() + 2) { [weak self] in
            guard let self, gen == generation else { return }
            applyWanted()
        }
    }

    private func close() {
        generation += 1
        observers.forEach(NotificationCenter.default.removeObserver)
        observers = []
        session?.stopRunning()
        encoder?.close()
        (running, applied, session, device, encoder) = (nil, nil, nil, nil, nil)
        lock.withLock { horizon = nil }
    }

    private func open(_ key: Key, _ s: CameraSettings) throws {
        close()
        let gen = generation
        guard let camera = AVCaptureDevice(uniqueID: key.camera) else { throw LinkError("This camera is not available") }
        guard let format = camera.format(width: key.width, height: key.height, fps: key.fps) else {
            throw LinkError("This camera does not have that resolution")
        }
        let session = AVCaptureSession()
        let output = AVCaptureVideoDataOutput()
        output.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange]
        output.alwaysDiscardsLateVideoFrames = true
        output.setSampleBufferDelegate(self, queue: queue)

        session.beginConfiguration()
        session.automaticallyConfiguresCaptureDeviceForWideColor = false
        let input = try AVCaptureDeviceInput(device: camera)
        guard session.canAddInput(input), session.canAddOutput(output) else { throw LinkError("Camera is in use") }
        session.addInput(input)
        session.addOutput(output)
        try camera.lockForConfiguration()
        camera.activeFormat = format
        if format.supportedColorSpaces.contains(.sRGB) { camera.activeColorSpace = .sRGB }
        camera.unlockForConfiguration()
        if let connection = output.connection(with: .video) {
            // The PC turns the picture. Some iPads turn it by default.
            if #available(iOS 17, *), connection.isVideoRotationAngleSupported(0) { connection.videoRotationAngle = 0 }
            if connection.isVideoMirroringSupported {
                connection.automaticallyAdjustsVideoMirroring = false
                connection.isVideoMirrored = false
            }
            if connection.isVideoStabilizationSupported {
                connection.preferredVideoStabilizationMode = stabilizationMode(key.stabilization) ?? .off
            }
        }
        #if !targetEnvironment(macCatalyst)
        if session.isMultitaskingCameraAccessSupported { session.isMultitaskingCameraAccessEnabled = true }
        #endif
        session.commitConfiguration()

        encoder = try Encoder(width: key.width, height: key.height, fps: key.fps, bitrate: s.bitrate, onFrame: onVideo) { [weak self] message in
            self?.queue.async {
                guard let self, gen == self.generation else { return }
                self.fail(message)
            }
        }
        (self.session, device, running, bitrate) = (session, camera, key, s.bitrate)
        observe(session, gen)
        if #available(iOS 17, *) {
            let coordinator = AVCaptureDevice.RotationCoordinator(device: camera, previewLayer: nil)
            lock.withLock { horizon = { Int(coordinator.videoRotationAngleForHorizonLevelCapture) } }
        }
        lock.withLock { facesUser = camera.position == .front }
        session.startRunning()
        if session.isRunning { onError(nil) }
    }

    private func observe(_ session: AVCaptureSession, _ gen: Int) {
        func on(_ name: Notification.Name, _ handle: @escaping (Streamer, Notification) -> Void) {
            observers.append(NotificationCenter.default.addObserver(forName: name, object: session, queue: nil) { [weak self] note in
                self?.queue.async {
                    guard let self, gen == self.generation else { return }
                    handle(self, note)
                }
            })
        }
        on(AVCaptureSession.runtimeErrorNotification) { streamer, note in
            streamer.fail((note.userInfo?[AVCaptureSessionErrorKey] as? Error)?.localizedDescription ?? "Camera error")
        }
        // iOS resumes an interrupted session by itself.
        on(AVCaptureSession.wasInterruptedNotification) { streamer, note in
            let reason = (note.userInfo?[AVCaptureSessionInterruptionReasonKey] as? Int).flatMap(AVCaptureSession.InterruptionReason.init)
            let message = switch reason {
            case .videoDeviceInUseByAnotherClient: "Another app is using the camera"
            case .videoDeviceNotAvailableDueToSystemPressure: "The phone is too hot, the camera is paused"
            case .videoDeviceNotAvailableWithMultipleForegroundApps: "Close the other app on the screen to use the camera"
            default: "The camera is paused, open Phoka on the phone"
            }
            streamer.onError(message)
        }
        on(AVCaptureSession.interruptionEndedNotification) { streamer, _ in
            streamer.encoder?.requestKeyframe()
            streamer.onError(nil)
        }
    }

    /// Only touches what changed: setting a focus or exposure mode again would make the camera hunt.
    private func update(_ s: CameraSettings) throws {
        guard let d = device else { return }
        let old = applied
        func changed<T: Equatable>(_ field: KeyPath<CameraSettings, T>) -> Bool { old?[keyPath: field] != s[keyPath: field] }
        try d.lockForConfiguration()
        defer { d.unlockForConfiguration() }

        if changed(\.lowLightFps), let range = d.activeFormat.range(fps: s.fps) {
            let slowest = s.lowLightFps ? min(Double(s.fps), max(range.minFrameRate, 15)) : Double(s.fps)
            d.activeVideoMinFrameDuration = CMTime(value: 1, timescale: CMTimeScale(s.fps))
            d.activeVideoMaxFrameDuration = CMTime(value: 1000, timescale: CMTimeScale(slowest * 1000))
        }
        if changed(\.zoom) {
            d.videoZoomFactor = s.zoom.clamped(d.minAvailableVideoZoomFactor, d.maxAvailableVideoZoomFactor)
        }

        let moved = changed(\.meterPoint)
        let point = s.meterPoint.flatMap { $0.count == 2 ? CGPoint(x: $0[0].clamped(0, 1), y: $0[1].clamped(0, 1)) : nil } ?? CGPoint(x: 0.5, y: 0.5)

        if !s.autoExposure && d.isExposureModeSupported(.custom) {
            if changed(\.autoExposure) || changed(\.iso) || changed(\.exposureNs) {
                let f = d.activeFormat
                let wanted = CMTime(value: min(s.exposureNs, 1_000_000_000 / Int64(s.fps)), timescale: 1_000_000_000)
                let duration = CMTimeClampToRange(wanted, range: CMTimeRange(start: f.minExposureDuration, end: f.maxExposureDuration))
                d.setExposureModeCustom(duration: duration, iso: Float(s.iso).clamped(f.minISO, f.maxISO))
            }
        } else {
            if changed(\.ev) {
                d.setExposureTargetBias(Float(Double(s.ev) * evStep).clamped(d.minExposureTargetBias, d.maxExposureTargetBias))
            }
            if moved || changed(\.autoExposure) || changed(\.exposureLock) {
                if d.isExposurePointOfInterestSupported { d.exposurePointOfInterest = point }
                let mode: AVCaptureDevice.ExposureMode = s.exposureLock ? .locked : .continuousAutoExposure
                if d.isExposureModeSupported(mode) { d.exposureMode = mode }
            }
        }

        if !s.autoFocus && d.minFocus > 0 {
            if changed(\.autoFocus) || changed(\.focus) {
                d.setFocusModeLocked(lensPosition: Float(1 - (s.focus / d.minFocus).clamped(0, 1)))
            }
        } else if moved || changed(\.autoFocus) {
            if d.isFocusPointOfInterestSupported { d.focusPointOfInterest = point }
            if d.isFocusModeSupported(.continuousAutoFocus) { d.focusMode = .continuousAutoFocus }
        }

        if changed(\.whiteBalance) || changed(\.whiteBalanceLock) {
            if let kelvin = temperatures[s.whiteBalance], d.isLockingWhiteBalanceWithCustomDeviceGainsSupported {
                var gains = d.deviceWhiteBalanceGains(for: .init(temperature: kelvin, tint: 0))
                for gain in [\AVCaptureDevice.WhiteBalanceGains.redGain, \.greenGain, \.blueGain] {
                    gains[keyPath: gain] = gains[keyPath: gain].clamped(1, d.maxWhiteBalanceGain)
                }
                d.setWhiteBalanceModeLocked(with: gains)
            } else {
                let mode: AVCaptureDevice.WhiteBalanceMode = s.whiteBalanceLock ? .locked : .continuousAutoWhiteBalance
                if d.isWhiteBalanceModeSupported(mode) { d.whiteBalanceMode = mode }
            }
        }

        if changed(\.torch), d.hasTorch {
            // Fails while the phone is hot, which is no reason to stop the video.
            if s.torch > 0 {
                try? d.setTorchModeOn(level: Float(min(s.torch, torchLevels)) / Float(torchLevels))
            } else {
                d.torchMode = .off
            }
        }
        applied = s
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput sample: CMSampleBuffer, from connection: AVCaptureConnection) {
        guard let session, let device, let encoder, let image = CMSampleBufferGetImageBuffer(sample) else { return }
        if frames % 10 == 0 {
            let now = Live(
                iso: Int(device.iso),
                exposureNs: Int64(device.exposureDuration.seconds * 1e9),
                focus: Double(1 - device.lensPosition) * device.minFocus)
            lock.withLock { latest = now }
        }
        frames += 1
        if paused { return }
        var time = CMSampleBufferGetPresentationTimeStamp(sample)
        // The PC measures delay against the host clock.
        if let clock = session.synchronizationClock { time = CMSyncConvertTime(time, from: clock, to: CMClockGetHostTimeClock()) }
        encoder.encode(image, captureUs: time.microseconds)
    }

    static func cameras() -> [CameraInfo] {
        // Wide first: the PC starts with the first back camera.
        AVCaptureDevice.DiscoverySession(
            deviceTypes: [.builtInWideAngleCamera, .builtInUltraWideCamera, .builtInTelephotoCamera], mediaType: .video, position: .unspecified
        ).devices.compactMap(\.info)
    }
}

/// The phone's clock, the same one that times camera frames.
func clockUs() -> UInt64 { CMClockGetTime(CMClockGetHostTimeClock()).microseconds }

private func stabilizationMode(_ mode: Int) -> AVCaptureVideoStabilizationMode? {
    switch mode {
    case 0: return .off
    case 1: return .standard
    // The cinematic modes hold frames back for up to a second. This one is stronger without that.
    case 2: if #available(iOS 17, *) { return .previewOptimized } else { return nil }
    default: return nil
    }
}

private extension CMTime {
    var microseconds: UInt64 { UInt64(max(0, CMTimeConvertScale(self, timescale: 1_000_000, method: .default).value)) }
}

extension Comparable {
    func clamped(_ low: Self, _ high: Self) -> Self { max(low, min(self, high)) }
}

private extension AVCaptureDevice.Format {
    var size: CMVideoDimensions { CMVideoFormatDescriptionGetDimensions(formatDescription) }

    func range(fps: Int) -> AVFrameRateRange? {
        videoSupportedFrameRateRanges.first { $0.minFrameRate <= Double(fps) && Double(fps) <= $0.maxFrameRate + 0.01 }
    }

    /// 8-bit video in a webcam shape. 10-bit and photo formats are no use here.
    var usable: Bool {
        let (w, h) = (Double(size.width), Double(size.height))
        return CMFormatDescriptionGetMediaSubType(formatDescription) == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
            && (640...3840).contains(size.width) && size.width % 2 == 0 && size.height % 2 == 0
            && [16.0 / 9, 4.0 / 3].contains { abs(w / h - $0) < 0.02 }
    }
}

private extension AVCaptureDevice {
    /// Closest focus in dioptres, the PC's unit; 0 for a fixed lens. iOS only gives a lens position from
    /// 0 (near) to 1 (far), which is roughly linear in dioptres, so distances on the PC are approximate.
    var minFocus: Double {
        guard isLockingFocusWithCustomLensPositionSupported else { return 0 }
        return minimumFocusDistance > 0 ? 1000 / Double(minimumFocusDistance) : 10
    }

    /// Several formats share a size. Widest view first, then the lowest top speed: the fast ones trade quality for it.
    func format(width: Int, height: Int, fps: Int) -> Format? {
        formats
            .filter { $0.usable && $0.size.width == width && $0.size.height == height && $0.range(fps: fps) != nil }
            .min { a, b in
                func top(_ f: Format) -> Double { f.videoSupportedFrameRateRanges.map(\.maxFrameRate).max() ?? 0 }
                return a.videoFieldOfView != b.videoFieldOfView ? a.videoFieldOfView > b.videoFieldOfView : top(a) < top(b)
            }
    }

    var info: CameraInfo? {
        let usable = formats.filter(\.usable)
        var sizes: [CameraInfo.Size] = []
        for f in usable {
            // H.264 encoders on older phones cannot keep up with 4K at 60.
            let rates = [24, 25, 30, 60].filter { f.range(fps: $0) != nil && ($0 <= 30 || f.size.width <= 1920) }
            if rates.isEmpty { continue }
            if let i = sizes.firstIndex(where: { $0.w == Int(f.size.width) && $0.h == Int(f.size.height) }) {
                sizes[i].fps = Set(sizes[i].fps + rates).sorted()
            } else {
                sizes.append(.init(w: Int(f.size.width), h: Int(f.size.height), fps: rates))
            }
        }
        guard !sizes.isEmpty else { return nil }
        sizes.sort { $0.w * $0.h > $1.w * $1.h }
        let manual = isExposureModeSupported(.custom)
        let shortest = usable.map(\.minExposureDuration.seconds).min()!, longest = usable.map(\.maxExposureDuration.seconds).max()!
        let view = Double(usable.map(\.videoFieldOfView).max()!) * .pi / 180
        return CameraInfo(
            id: uniqueID,
            front: position == .front,
            focalMm: view > 0 ? Int(18 / tan(view / 2)) : 0, // 35 mm film is 36 mm wide
            sizes: sizes,
            zoom: [1, min(10, Double(usable.map(\.videoMaxZoomFactor).max()!))],
            ev: [Int(Double(max(minExposureTargetBias, -4)) / evStep), Int(Double(min(maxExposureTargetBias, 4)) / evStep)],
            evStep: evStep,
            iso: manual ? [Int(usable.map(\.minISO).min()!.rounded(.up)), Int(usable.map(\.maxISO).max()!)] : nil,
            exposureNs: manual ? [Int64(shortest * 1e9), Int64(longest * 1e9)] : nil,
            minFocus: minFocus,
            torchLevels: hasTorch ? torchLevels : 0,
            whiteBalance: [1] + (isLockingWhiteBalanceWithCustomDeviceGainsSupported ? temperatures.keys.sorted() : []),
            stabilization: [0, 1, 2].filter { mode in
                mode == 0 || stabilizationMode(mode).map { m in usable.contains { $0.isVideoStabilizationModeSupported(m) } } == true
            })
    }
}

import Foundation
import UIKit

private let port: UInt16 = 4748
// No I, L, O, U: hard to misread. 12 characters = 60 bits.
private let alphabet = Array("0123456789ABCDEFGHJKMNPQRSTVWXYZ")

/// Made once and kept out of backups, so it never ends up on another device.
let pairingCode: String = {
    var url = URL.applicationSupportDirectory.appending(path: "code")
    if let saved = try? String(contentsOf: url, encoding: .utf8), saved.count == 12 { return saved }
    let code = String((0..<12).map { _ in alphabet.randomElement()! })
    do {
        try FileManager.default.createDirectory(at: .applicationSupportDirectory, withIntermediateDirectories: true)
        try Data(code.utf8).write(to: url, options: [.atomic, .completeFileProtection])
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try url.setResourceValues(values)
    } catch {
        NSLog("could not save the pairing code: %@", "\(error)")
    }
    return code
}()

/// Waits for a PC over Wi-Fi. The camera is only open while one is connected.
@MainActor final class CameraServer: ObservableObject {
    /// Nil while stopped.
    @Published private(set) var status: String?
    @Published private(set) var streaming = false
    private var run: Run?

    func start() {
        guard run == nil else { return }
        let run = Run(name: UIDevice.current.name, code: pairingCode)
        run.onConnected = { [weak self, weak run] connected in
            DispatchQueue.main.async {
                guard let self, let run, self.run === run else { return }
                self.show(connected)
            }
        }
        self.run = run
        show(false)
        run.start()
    }

    func stop() {
        run?.stop()
        run = nil
        (status, streaming) = (nil, false)
    }

    private func show(_ connected: Bool) {
        (status, streaming) = (connected ? "Connected over Wi-Fi" : "Waiting for your PC", connected)
    }
}

/// Everything between one start and stop. iOS takes sockets away from apps in the background, so each start gets new ones.
private final class Run: @unchecked Sendable {
    var onConnected: (Bool) -> Void = { _ in }
    private let name: String
    private let code: String
    private let lock = NSLock()
    private var stopped = false
    private var sockets: [ObjectIdentifier: Socket] = [:]
    private var client: Link?
    private var phone = PhoneState()

    init(name: String, code: String) { (self.name, self.code) = (name, code) }

    private var isStopped: Bool { lock.withLock { stopped } }

    func start() {
        refresh()
        thread("listen") { [self] in
            while !isStopped {
                do { try listen() } catch {
                    NSLog("listener: %@", "\(error)")
                    Thread.sleep(forTimeInterval: 0.3) // the previous run may still hold the port
                }
            }
        }
    }

    func stop() {
        lock.withLock {
            stopped = true
            sockets.values.forEach { $0.shutdown() }
        }
    }

    /// Accepts connections and answers PCs that search the network.
    private func listen() throws {
        let tcp = try bound(SOCK_STREAM)
        defer { close(tcp) }
        let udp = try bound(SOCK_DGRAM)
        defer { close(udp) }
        guard Darwin.listen(tcp, 8) == 0 else { throw LinkError.errno("listen") }
        var polled = [tcp, udp].map { pollfd(fd: $0, events: Int16(POLLIN), revents: 0) }
        while !isStopped {
            guard poll(&polled, 2, 250) >= 0 || errno == EINTR else { throw LinkError.errno("poll") }
            if polled.contains(where: { $0.revents & Int16(POLLERR | POLLHUP | POLLNVAL) != 0 }) { throw LinkError("socket lost") }
            if polled[1].revents != 0 { answerSearch(udp) }
            if polled[0].revents != 0 {
                let fd = accept(tcp, nil, nil)
                if fd >= 0 { thread("client") { [self] in handle(Socket(fd)) } }
            }
        }
    }

    private func bound(_ type: Int32) throws -> Int32 {
        let fd = socket(AF_INET, type, 0)
        guard fd >= 0 else { throw LinkError.errno("socket") }
        set(fd, SOL_SOCKET, SO_REUSEADDR, Int32(1))
        _ = fcntl(fd, F_SETFL, O_NONBLOCK)
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = port.bigEndian
        let result = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) }
        }
        if result != 0 {
            let error = LinkError.errno("bind")
            close(fd)
            throw error
        }
        return fd
    }

    private func answerSearch(_ fd: Int32) {
        var buffer = [UInt8](repeating: 0, count: 64)
        var from = sockaddr_storage()
        var length = socklen_t(MemoryLayout<sockaddr_storage>.size)
        withUnsafeMutablePointer(to: &from) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { address in
                let n = recvfrom(fd, &buffer, buffer.count, 0, address, &length)
                // The PC also sends single bytes all the time, only to keep its radio awake.
                guard n > 0, buffer.prefix(n).elementsEqual("PHOKA?".utf8) else { return }
                let reply = Array("PHOKA!\(name)".utf8)
                _ = sendto(fd, reply, reply.count, 0, address, length)
            }
        }
    }

    private func handle(_ socket: Socket) {
        let id = ObjectIdentifier(socket)
        guard lock.withLock({
            if !stopped { sockets[id] = socket }
            return !stopped
        }) else { return }
        defer { _ = lock.withLock { sockets.removeValue(forKey: id) } }
        _ = fcntl(socket.fd, F_SETFL, 0) // inherited from the listener
        set(socket.fd, SOL_SOCKET, SO_NOSIGPIPE, Int32(1))
        set(socket.fd, SOL_SOCKET, SO_RCVTIMEO, timeval(tv_sec: 5, tv_usec: 0))
        set(socket.fd, IPPROTO_TCP, TCP_NODELAY, Int32(1))
        // The Wi-Fi radio sends this in its video queue, ahead of other traffic.
        set(socket.fd, SOL_SOCKET, SO_NET_SERVICE_TYPE, NET_SERVICE_TYPE_VI)
        set(socket.fd, IPPROTO_IP, IP_TOS, Int32(0xB8))
        do {
            let link = try Link(socket, psk: Data(code.utf8))
            // Nothing is sent and no camera opens until the PC has proven it knows the pairing code.
            let first = try link.read()
            guard lock.withLock({
                if client != nil || stopped { return false }
                client = link
                return true
            }) else { return socket.shutdown() }
            defer {
                socket.shutdown()
                lock.withLock { client = nil }
                onConnected(false)
            }
            onConnected(true)
            try stream(link, first)
        } catch {
            NSLog("client ended: %@", "\(error)")
        }
    }

    private func stream(_ link: Link, _ first: Data) throws {
        let queue = Outbox()
        let pacer = Pacer(max: 0)
        let report = Report()
        weak var current: Streamer?
        let streamer = Streamer(onVideo: { key, captureUs, data in
            // A keyframe means a fresh encoder or a request after an error.
            if key { pacer.reset() }
            let now = clockUs()
            report.encoded(ms: (Double(now) - Double(captureUs)) / 1000)
            pacer.sent(captureUs, bytes: data.count, now: Int64(now) * 1000)
            current?.adapt(pacer.bitrate, pacer.paused)
            queue.add(Data([Message.video, key ? 1 : 0]) + captureUs.bytes + data)
        }, onError: { report.failed($0) })
        current = streamer

        let written = DispatchSemaphore(value: 0)
        thread("writer") { [self] in
            defer {
                link.close()
                written.signal()
            }
            do {
                try link.write(message(Message.json, Info(name: name, cameras: Streamer.cameras())))
                var nextStatus: UInt64 = 0
                while !queue.isClosed {
                    let now = clockUs()
                    if now >= nextStatus {
                        try link.write(message(Message.status, status(streamer, report)))
                        nextStatus = now + 500_000
                    }
                    if let data = queue.next(timeout: 0.2) { try link.write(data) }
                }
            } catch {
                NSLog("writer ended: %@", "\(error)")
            }
        }
        defer {
            link.close()
            queue.close()
            streamer.release()
            written.wait()
        }

        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        var m = first
        while !isStopped {
            switch m[0] {
            case Message.json:
                let settings = try decoder.decode(CameraSettings.self, from: m.dropFirst())
                guard settings.fps > 0, settings.bitrate > 0 else { throw LinkError("bad settings") }
                pacer.limit(settings.bitrate)
                streamer.apply(settings)
                streamer.adapt(pacer.bitrate, pacer.paused)
            case Message.ack where m.count >= 9:
                pacer.acked(m.number(at: 1, as: UInt64.self), now: Int64(clockUs()) * 1000)
                streamer.adapt(pacer.bitrate, pacer.paused)
            case Message.ping where m.count >= 9: queue.add(m.prefix(9) + clockUs().bytes)
            case Message.keyframe: streamer.requestKeyframe()
            default: break
            }
            m = try link.read()
        }
    }

    private func status(_ streamer: Streamer, _ report: Report) -> Status {
        refresh()
        let phone = lock.withLock { self.phone }
        let turned = streamer.front ? 90 - phone.orientation : 90 + phone.orientation
        let (ms, error) = report.values
        return Status(
            live: streamer.live, rotation: streamer.rotation ?? (turned + 360) % 360,
            battery: phone.battery, charging: phone.charging, phoneMs: ms, error: error)
    }

    /// UIKit only answers on the main thread. The writer must not wait for it, so it uses the previous answer.
    private func refresh() {
        DispatchQueue.main.async { [self] in
            let device = UIDevice.current
            device.isBatteryMonitoringEnabled = true
            if !device.isGeneratingDeviceOrientationNotifications { device.beginGeneratingDeviceOrientationNotifications() }
            lock.withLock {
                phone.battery = device.batteryLevel < 0 ? -1 : Int((device.batteryLevel * 100).rounded())
                phone.charging = [.charging, .full].contains(device.batteryState)
                // Clockwise from portrait. Lying flat keeps the last one.
                switch device.orientation {
                case .portrait: phone.orientation = 0
                case .landscapeRight: phone.orientation = 90
                case .portraitUpsideDown: phone.orientation = 180
                case .landscapeLeft: phone.orientation = 270
                default: break
                }
            }
        }
    }
}

private struct PhoneState {
    var battery = -1
    var charging = false
    var orientation = 270 // landscape, the usual webcam position
}

private struct Info: Encodable {
    var name: String
    var cameras: [CameraInfo]
}

/// Matches PhoneStatus in model.rs. No temperature: iOS does not tell.
private struct Status: Encodable {
    var live: Live
    var rotation, battery: Int
    var charging: Bool
    var phoneMs: Double
    var error: String?
}

private func message(_ type: UInt8, _ value: some Encodable) throws -> Data {
    let encoder = JSONEncoder()
    encoder.keyEncodingStrategy = .convertToSnakeCase
    return try Data([type]) + encoder.encode(value)
}

/// What the camera side tells the status messages.
private final class Report: @unchecked Sendable {
    private let lock = NSLock()
    private var ms = 0.0 // capture to encoded, running average
    private var error: String?

    func encoded(ms new: Double) { lock.withLock { ms += (new - ms) / 16 } }
    func failed(_ message: String?) { lock.withLock { error = message } }
    var values: (Double, String?) { lock.withLock { (ms, error) } }
}

/// Messages waiting for the writer thread.
private final class Outbox: @unchecked Sendable {
    private let condition = NSCondition()
    private var items: [Data] = []
    private var closed = false

    var isClosed: Bool { condition.withLock { closed } }

    func add(_ data: Data) {
        condition.withLock {
            items.append(data)
            condition.signal()
        }
    }

    func next(timeout: TimeInterval) -> Data? {
        condition.withLock {
            let end = Date(timeIntervalSinceNow: timeout)
            while items.isEmpty && !closed && condition.wait(until: end) {}
            return items.isEmpty || closed ? nil : items.removeFirst()
        }
    }

    func close() {
        condition.withLock {
            closed = true
            condition.signal()
        }
    }
}

private func thread(_ name: String, _ body: @escaping () -> Void) {
    let t = Thread(block: body)
    t.name = name
    t.qualityOfService = .userInteractive
    t.start()
}

private func set<T>(_ fd: Int32, _ level: Int32, _ option: Int32, _ value: T) {
    withUnsafePointer(to: value) { _ = setsockopt(fd, level, option, $0, socklen_t(MemoryLayout<T>.size)) }
}

/// The phone's own Wi-Fi address, for networks where the PC cannot search.
func wifiAddress() -> String? {
    var list: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&list) == 0 else { return nil }
    defer { freeifaddrs(list) }
    for entry in sequence(first: list, next: { $0?.pointee.ifa_next }) {
        guard let entry = entry?.pointee else { break }
        guard String(cString: entry.ifa_name) == "en0", let address = entry.ifa_addr, address.pointee.sa_family == UInt8(AF_INET) else { continue }
        var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
        if getnameinfo(address, socklen_t(address.pointee.sa_len), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 {
            return String(cString: host)
        }
    }
    return nil
}

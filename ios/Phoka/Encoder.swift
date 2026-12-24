import CoreMedia
import Foundation
import VideoToolbox

/// Hardware H.264, one frame out for each frame in. Frames come out as Annex B on VideoToolbox's own thread.
final class Encoder: @unchecked Sendable {
    private let session: VTCompressionSession
    private let onFrame: (_ key: Bool, _ captureUs: UInt64, _ data: Data) -> Void
    private let onError: (String) -> Void
    private let lock = NSLock()
    private var needsKey = true

    init(
        width: Int, height: Int, fps: Int, bitrate: Int,
        onFrame: @escaping (Bool, UInt64, Data) -> Void, onError: @escaping (String) -> Void
    ) throws {
        func create(lowLatency: Bool) -> (OSStatus, VTCompressionSession?) {
            var made: VTCompressionSession?
            let spec = lowLatency ? [kVTVideoEncoderSpecification_EnableLowLatencyRateControl: kCFBooleanTrue] as CFDictionary : nil
            let status = VTCompressionSessionCreate(
                allocator: nil, width: Int32(width), height: Int32(height), codecType: kCMVideoCodecType_H264,
                encoderSpecification: spec, imageBufferAttributes: nil, compressedDataAllocator: nil,
                outputCallback: nil, refcon: nil, compressionSessionOut: &made)
            return (status, made)
        }
        // Not every chip has the low latency mode for every size.
        var (status, made) = create(lowLatency: true)
        if made == nil { (status, made) = create(lowLatency: false) }
        guard let made else { throw LinkError("The encoder rejected the resolution (\(status))") }
        session = made
        self.onFrame = onFrame
        self.onError = onError
        // An encoder that does not know a property keeps its default, which is fine for all of these.
        let properties: [(CFString, Any)] = [
            (kVTCompressionPropertyKey_RealTime, true),
            (kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_High_AutoLevel),
            (kVTCompressionPropertyKey_AllowFrameReordering, false),
            (kVTCompressionPropertyKey_ExpectedFrameRate, fps),
            (kVTCompressionPropertyKey_AverageBitRate, bitrate),
            // Keyframes are big bursts that delay what follows. The link is reliable, so the PC asks when it needs one.
            (kVTCompressionPropertyKey_MaxKeyFrameInterval, fps * 3600),
            (kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, 3600),
            (kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2),
            (kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2),
            (kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2),
        ]
        for (key, value) in properties { VTSessionSetProperty(session, key: key, value: value as CFTypeRef) }
        VTCompressionSessionPrepareToEncodeFrames(session)
    }

    func setBitrate(_ bitrate: Int) {
        VTSessionSetProperty(session, key: kVTCompressionPropertyKey_AverageBitRate, value: bitrate as CFNumber)
    }

    func requestKeyframe() { lock.withLock { needsKey = true } }

    func encode(_ image: CVImageBuffer, captureUs: UInt64) {
        let forced = lock.withLock {
            defer { needsKey = false }
            return needsKey
        }
        let options = forced ? [kVTEncodeFrameOptionKey_ForceKeyFrame: kCFBooleanTrue] as CFDictionary : nil
        let time = CMTime(value: CMTimeValue(captureUs), timescale: 1_000_000)
        let result = VTCompressionSessionEncodeFrame(
            session, imageBuffer: image, presentationTimeStamp: time, duration: .invalid, frameProperties: options, infoFlagsOut: nil
        ) { [self] status, _, sample in
            guard status == noErr else { return onError("Encoder: \(status)") }
            guard let sample, let (key, data) = annexB(sample) else {
                if forced { requestKeyframe() } // dropped, so the next one has to do it
                return
            }
            onFrame(key, captureUs, data)
        }
        if result != noErr { onError("Encoder: \(result)") }
    }

    /// No frames come out after this returns.
    func close() {
        VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: .invalid)
        VTCompressionSessionInvalidate(session)
    }
}

private let startCode = Data([0, 0, 0, 1])

/// VideoToolbox puts lengths before NAL units and keeps SPS/PPS apart; the PC wants start codes,
/// and SPS/PPS in every keyframe so it can start decoding at any of them.
private func annexB(_ sample: CMSampleBuffer) -> (key: Bool, data: Data)? {
    guard let block = CMSampleBufferGetDataBuffer(sample), let format = CMSampleBufferGetFormatDescription(sample) else { return nil }
    let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[CFString: Any]]
    let key = attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool != true
    var out = Data()
    if key {
        var count = 0
        CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            format, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &count, nalUnitHeaderLengthOut: nil)
        for i in 0..<count {
            var bytes: UnsafePointer<UInt8>?
            var size = 0
            guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                format, parameterSetIndex: i, parameterSetPointerOut: &bytes, parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
            ) == noErr, let bytes else { return nil }
            out += startCode
            out.append(bytes, count: size)
        }
    }
    guard let units = try? block.dataBytes() else { return nil }
    var at = 0
    while at + 4 <= units.count {
        let size = Int(units.number(at: at, as: UInt32.self))
        guard at + 4 + size <= units.count else { return nil }
        out += startCode
        out += units[(at + 4)..<(at + 4 + size)]
        at += 4 + size
    }
    return (key, out)
}

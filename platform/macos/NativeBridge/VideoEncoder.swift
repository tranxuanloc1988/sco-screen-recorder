import AVFoundation
import VideoToolbox

/// VideoToolbox H.264/HEVC + AVAssetWriter MP4/MOV.
/// Writes `<stem>.part.<ext>` first; finalize renames on clean stop —
/// crash leaves a recoverable .part file (V3 contract).
final class VideoEncoder {
    enum Codec { case h264, hevc }
    enum Container { case mp4, mov }

    // TODO(P4): VTCompressionSession (HW preferred, SW tier-1),
    // AVAssetWriter video+audio inputs, AAC .mic2.m4a sidecar,
    // finalize → rename .part → final.
}

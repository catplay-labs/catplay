"""Desktop-only PCM output, without ffplay's demuxer/decoder/playback clock.

Reference: headswap 5681f806, pc-headunit/carlife_hu.py::_PcmOut uses
sounddevice/PortAudio for PCM. Here blocking writes run in this child process;
the existing bounded Player queue keeps them off the USB receive loop.
"""
import argparse
import json
import sys
import time


def validate_driver():
    import sounddevice
    sounddevice.check_output_settings(samplerate=48000, channels=2, dtype="int16")


def play(source, driver, rate, channels, bits, report):
    frame_bytes = channels * bits // 8
    chunk_bytes = max(1, rate // 50) * frame_bytes
    written, underflows, last_report = 0, 0, -float("inf")
    pending = b""
    with driver.RawOutputStream(samplerate=rate, channels=channels,
                                dtype="int16" if bits == 16 else "uint8",
                                latency="low") as stream:
        report("pcm_output_opened", rate=rate, channels=channels, bits=bits,
               driver_latency_s=stream.latency)
        while True:
            # A persistent stream has no EOF at CarLife STOP. read1 plays the
            # available tail immediately instead of waiting for a full quantum.
            data = source.read1(chunk_bytes)
            if not data:
                if pending:
                    raise ValueError(f"PCM EOF contains a partial {frame_bytes}-byte sample frame")
                break
            data = pending + data
            aligned = len(data) // frame_bytes * frame_bytes
            pending = data[aligned:]
            data = data[:aligned]
            if not data:
                continue
            if stream.write(data):
                underflows += 1
                now = time.monotonic()
                if now - last_report >= 1:
                    report("pcm_output_underflow", count=underflows)
                    last_report = now
            written += len(data)
    report("pcm_output_closed", written_bytes=written, underflows=underflows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rate", type=int, required=True)
    parser.add_argument("--channels", type=int, choices=(1, 2), required=True)
    parser.add_argument("--bits", type=int, choices=(8, 16), required=True)
    args = parser.parse_args()
    import sounddevice

    def report(event, **fields):
        print(json.dumps({"event": event, **fields}), file=sys.stderr, flush=True)

    play(sys.stdin.buffer, sounddevice, args.rate, args.channels, args.bits, report)


if __name__ == "__main__":
    main()

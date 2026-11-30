# Speaks with the user's cloned Chatterbox voice for Rust Vesper (speak.rs).
# Protocol: one JSON line per request on stdin ({"text": ...}); for each, one JSON header line
# ({"samples": n}) on stdout followed by n little-endian float32 samples.
import json
import struct
import sys


def main() -> None:
    device, voice_path = sys.argv[1], sys.argv[2]
    # stdout carries the protocol; anything libraries print goes to stderr instead.
    out = sys.stdout.buffer
    sys.stdout = sys.stderr
    from chatterbox.tts_turbo import ChatterboxTurboTTS

    try:
        model = ChatterboxTurboTTS.from_pretrained(device=device)
    except Exception:
        # The RTX GPU disappears on battery; CPU still works, just slower.
        model = ChatterboxTurboTTS.from_pretrained(device="cpu")
    if voice_path:
        # norm_loudness=False sidesteps chatterbox-tts's float64 upcast bug (see Python Vesper's tts.py).
        model.prepare_conditionals(voice_path, norm_loudness=False)
    out.write((json.dumps({"ready": True, "rate": model.sr}) + "\n").encode())
    out.flush()
    for line in sys.stdin:
        try:
            text = json.loads(line)["text"]
            samples = model.generate(text).squeeze(0).cpu().numpy().astype("float32").tolist()
        except Exception as exc:
            print(f"chatterbox: {exc}", file=sys.stderr, flush=True)
            samples = []
        out.write((json.dumps({"samples": len(samples)}) + "\n").encode())
        out.write(struct.pack(f"<{len(samples)}f", *samples))
        out.flush()


if __name__ == "__main__":
    main()

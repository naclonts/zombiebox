#!/usr/bin/env python3
"""Remaster shared 22,050 Hz 16-bit mono WAV assets for Zombiebox.

Applies Robert Bristow-Johnson (RBJ) biquad EQ, DC removal, smooth start/end
fades, tail tightening, loudness balancing, and -1.0 dBFS soft-limiting to
reduce med-high harshness and prevent clipping across Web and Android.

Leaves zombie-alert.wav, zombie-hurt.wav, and zombie-death.wav untouched.
"""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import math
from pathlib import Path
import struct
import wave

import numpy as np

SAMPLE_RATE = 22050
SOFT_LIMIT_DBFS = -1.0
FADE_IN_MS = 2.0
END_FADE_MS = 2.0

BLAST_FILES = {"rocket.wav", "fuel-pump.wav"}

UNTOUCHED_FILES = {
    "zombie-alert.wav",
    "zombie-hurt.wav",
    "zombie-death.wav",
}


@dataclass(frozen=True)
class BiquadCoeffs:
    b0: float
    b1: float
    b2: float
    a1: float
    a2: float


def normalize_biquad(b0: float, b1: float, b2: float, a0: float, a1: float, a2: float) -> BiquadCoeffs:
    return BiquadCoeffs(b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)


def make_hpf(freq_hz: float, q: float = 0.70710678, sr: int = SAMPLE_RATE) -> BiquadCoeffs:
    w0 = 2.0 * math.pi * freq_hz / sr
    cos_w0 = math.cos(w0)
    alpha = math.sin(w0) / (2.0 * q)
    return normalize_biquad(
        (1.0 + cos_w0) * 0.5,
        -(1.0 + cos_w0),
        (1.0 + cos_w0) * 0.5,
        1.0 + alpha,
        -2.0 * cos_w0,
        1.0 - alpha,
    )


def make_peaking(freq_hz: float, db_gain: float, q: float, sr: int = SAMPLE_RATE) -> BiquadCoeffs:
    w0 = 2.0 * math.pi * freq_hz / sr
    cos_w0 = math.cos(w0)
    amp = 10.0 ** (db_gain / 40.0)
    alpha = math.sin(w0) / (2.0 * q)
    return normalize_biquad(
        1.0 + alpha * amp,
        -2.0 * cos_w0,
        1.0 - alpha * amp,
        1.0 + alpha / amp,
        -2.0 * cos_w0,
        1.0 - alpha / amp,
    )


def make_high_shelf(freq_hz: float, db_gain: float, slope: float = 1.0, sr: int = SAMPLE_RATE) -> BiquadCoeffs:
    w0 = 2.0 * math.pi * freq_hz / sr
    cos_w0 = math.cos(w0)
    sin_w0 = math.sin(w0)
    amp = 10.0 ** (db_gain / 40.0)
    alpha = (sin_w0 * 0.5) * math.sqrt((amp + 1.0 / amp) * (1.0 / slope - 1.0) + 2.0)
    two_sqrt_a_alpha = 2.0 * math.sqrt(amp) * alpha
    return normalize_biquad(
        amp * ((amp + 1.0) + (amp - 1.0) * cos_w0 + two_sqrt_a_alpha),
        -2.0 * amp * ((amp - 1.0) + (amp + 1.0) * cos_w0),
        amp * ((amp + 1.0) + (amp - 1.0) * cos_w0 - two_sqrt_a_alpha),
        (amp + 1.0) - (amp - 1.0) * cos_w0 + two_sqrt_a_alpha,
        2.0 * ((amp - 1.0) - (amp + 1.0) * cos_w0),
        (amp + 1.0) - (amp - 1.0) * cos_w0 - two_sqrt_a_alpha,
    )


def apply_biquad(samples: list[float], c: BiquadCoeffs) -> list[float]:
    out = [0.0] * len(samples)
    x1 = x2 = y1 = y2 = 0.0
    b0, b1, b2, a1, a2 = c.b0, c.b1, c.b2, c.a1, c.a2
    for i, x0 in enumerate(samples):
        y0 = b0 * x0 + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2
        x2, x1 = x1, x0
        y2, y1 = y1, y0
        out[i] = y0
    return out


def remove_dc(samples: list[float]) -> list[float]:
    if not samples:
        return samples
    mean = sum(samples) / len(samples)
    return [v - mean for v in samples]


def apply_fade_in(samples: list[float], fade_ms: float, sr: int = SAMPLE_RATE) -> list[float]:
    n_fade = min(len(samples), max(1, int(round(fade_ms * 0.001 * sr))))
    out = list(samples)
    for i in range(n_fade):
        out[i] *= 0.5 * (1.0 - math.cos(math.pi * i / n_fade))
    return out


def apply_fade_out(samples: list[float], fade_ms: float, sr: int = SAMPLE_RATE) -> list[float]:
    n_fade = min(len(samples), max(1, int(round(fade_ms * 0.001 * sr))))
    out = list(samples)
    if n_fade == 1:
        out[-1] = 0.0
        return out
    start = len(out) - n_fade
    for i in range(n_fade):
        out[start + i] *= 0.5 * (1.0 + math.cos(math.pi * i / (n_fade - 1)))
    return out


def trim_and_fade_tail(samples: list[float], target_ms: float, fade_ms: float, sr: int = SAMPLE_RATE) -> list[float]:
    target_len = min(len(samples), max(1, int(round(target_ms * 0.001 * sr))))
    return apply_fade_out(samples[:target_len], fade_ms, sr)


def soft_limit(samples: list[float], ceiling_db: float = SOFT_LIMIT_DBFS, knee_ratio: float = 0.75) -> list[float]:
    ceiling = 10.0 ** (ceiling_db / 20.0)
    threshold = ceiling * knee_ratio
    headroom = ceiling - threshold
    out = [0.0] * len(samples)
    for i, v in enumerate(samples):
        av = abs(v)
        if av <= threshold:
            out[i] = v
        else:
            sign = 1.0 if v >= 0.0 else -1.0
            out[i] = sign * (threshold + headroom * math.tanh((av - threshold) / headroom))
    return out


def load_wav_mono16(path: Path) -> tuple[int, list[float]]:
    with wave.open(str(path), "rb") as wf:
        if wf.getnchannels() != 1 or wf.getsampwidth() != 2 or wf.getframerate() != SAMPLE_RATE:
            raise ValueError(
                f"{path}: expected 22050 Hz 16-bit mono PCM, got "
                f"{wf.getframerate()} Hz, {wf.getsampwidth() * 8}-bit, {wf.getnchannels()} ch"
            )
        frames = wf.readframes(wf.getnframes())
    ints = struct.unpack(f"<{len(frames) // 2}h", frames)
    return SAMPLE_RATE, [v / 32768.0 for v in ints]


def save_wav_mono16(path: Path, samples: list[float], sr: int = SAMPLE_RATE) -> None:
    ceiling = 10.0 ** (SOFT_LIMIT_DBFS / 20.0)
    ints = []
    for v in samples:
        clamped = max(-ceiling, min(ceiling, v))
        ints.append(max(-32767, min(32767, int(round(clamped * 32767.0)))))
    raw = struct.pack(f"<{len(ints)}h", *ints)
    with wave.open(str(path), "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        wf.writeframes(raw)


def remaster_samples(filename: str, samples: list[float]) -> list[float]:
    s0_nonzero = abs(samples[0]) > 1e-6 if samples else False
    x = remove_dc(samples)
    if filename in ("pistol.wav", "rifle.wav", "shotgun.wav", "flame.wav") or s0_nonzero:
        x = apply_fade_in(x, FADE_IN_MS)

    if filename == "pistol.wav":
        x = apply_biquad(x, make_hpf(60.0))
        x = apply_biquad(x, make_peaking(260.0, +4.5, 0.85))
        x = apply_biquad(x, make_peaking(2400.0, -5.5, 0.70))
        x = apply_biquad(x, make_high_shelf(4500.0, -4.0))
        x = trim_and_fade_tail(x, target_ms=330.0, fade_ms=65.0)
    elif filename == "rifle.wav":
        x = apply_biquad(x, make_hpf(60.0))
        x = apply_biquad(x, make_peaking(250.0, +4.0, 0.85))
        x = apply_biquad(x, make_peaking(2600.0, -6.0, 0.70))
        x = apply_biquad(x, make_high_shelf(4500.0, -4.5))
        x = trim_and_fade_tail(x, target_ms=270.0, fade_ms=55.0)
        # Bring A-weighted loudness down ~3.5 dB overall to sit coherently with pistol.
        trim_gain = 10.0 ** (-1.1 / 20.0)
        x = [v * trim_gain for v in x]
    elif filename == "shotgun.wav":
        x = apply_biquad(x, make_hpf(50.0))
        x = apply_biquad(x, make_peaking(200.0, +4.5, 0.85))
        x = apply_biquad(x, make_peaking(3200.0, -6.0, 0.70))
        x = apply_biquad(x, make_high_shelf(4800.0, -5.0))
    elif filename == "flame.wav":
        x = apply_biquad(x, make_peaking(340.0, +3.5, 0.80))
        x = apply_biquad(x, make_peaking(2400.0, -4.5, 0.70))
        x = apply_biquad(x, make_high_shelf(4000.0, -4.0))
    elif filename in ("rocket-launch.wav", "rocket.wav", "fuel-pump.wav"):
        x = apply_biquad(x, make_peaking(220.0, +2.5, 0.85))
        x = apply_biquad(x, make_peaking(3000.0, -3.5, 0.75))
    else:
        raise ValueError(f"Unexpected WAV file for remastering: {filename}")

    x = soft_limit(x, SOFT_LIMIT_DBFS)
    x = remove_dc(x)
    x = apply_fade_in(x, FADE_IN_MS)
    x = apply_fade_out(x, END_FADE_MS)
    return x


def remaster_heavy_blast(filename: str, samples: list[float]) -> list[float]:
    """Keep the recorded crack and add a decaying low-mid rumble audible on small speakers."""
    rocket = filename == "rocket.wav"
    recorded = apply_biquad(remove_dc(samples), make_peaking(240.0, 5.0, 0.85))
    recorded = apply_biquad(recorded, make_high_shelf(1800.0, -3.0))

    rng = np.random.default_rng(471 if rocket else 582)
    t = np.arange(len(samples)) / SAMPLE_RATE
    noise = rng.uniform(-1.0, 1.0, len(samples))
    noise = apply_biquad(noise, make_hpf(82.0, q=0.60))
    noise = apply_biquad(noise, make_high_shelf(300.0, -35.0))
    noise = np.asarray(noise) / max(np.std(noise), 1e-6)

    start_hz, end_hz = (96.0, 43.0) if rocket else (112.0, 54.0)
    phase = 2.0 * np.pi * (end_hz * t + (start_hz - end_hz) * -np.expm1(-8.0 * t) / 8.0)
    pressure = (np.sin(phase) + 0.37 * np.sin(phase * 2.03)) * np.exp(-t * 11.0)
    echo = np.maximum(t - 0.085, 0.0)
    envelope = (1.0 - np.exp(-t * 80.0)) * np.exp(-t * 3.2)
    envelope += 0.46 * (1.0 - np.exp(-echo * 36.0)) * np.exp(-echo * 4.5)
    rumble = 0.35 * pressure + 0.15 * noise * envelope

    mixed = 1.62 * np.asarray(recorded) + rumble
    mixed = remove_dc(soft_limit(remove_dc(mixed.tolist())))
    mixed = apply_fade_in(mixed, FADE_IN_MS)
    return apply_fade_out(mixed, 100.0)


def a_weight_gain_sq(freqs: np.ndarray) -> np.ndarray:
    f2 = np.maximum(freqs ** 2, 1e-6)
    num = (12194.0 ** 2) * (f2 ** 2)
    den = (f2 + 20.6 ** 2) * np.sqrt((f2 + 107.7 ** 2) * (f2 + 737.9 ** 2)) * (f2 + 12194.0 ** 2)
    return ((num / den) * 1.2589254) ** 2


def measure_metrics(samples: list[float], sr: int = SAMPLE_RATE) -> dict[str, float | int]:
    arr = np.asarray(samples, dtype=np.float64)
    dc = float(np.mean(arr))
    peak = float(np.max(np.abs(arr)))
    peak_db = 20.0 * math.log10(max(peak, 1e-12))
    q16 = np.clip(np.round(arr * 32767.0), -32768, 32767)
    clipped = int(np.sum(np.abs(q16) >= 32767))

    nfft = max(4096, 1 << int(math.ceil(math.log2(max(len(arr), 1)))))
    spec = np.fft.rfft(arr - dc, n=nfft)
    freqs = np.fft.rfftfreq(nfft, 1.0 / sr)
    a_mag2 = (np.abs(spec) ** 2) * a_weight_gain_sq(freqs)
    tot = float(np.sum(a_mag2)) + 1e-20
    low_pct = float(np.sum(a_mag2[(freqs >= 80.0) & (freqs <= 500.0)])) / tot * 100.0
    hi_pct = float(np.sum(a_mag2[(freqs >= 1200.0) & (freqs <= 5000.0)])) / tot * 100.0
    centroid = float(np.sum(freqs * a_mag2)) / tot
    a_rms = math.sqrt(2.0 * float(np.sum(a_mag2[1:-1])) / (nfft * max(len(arr), 1)) + 1e-20)
    a_db = 20.0 * math.log10(a_rms)
    return {
        "dur_ms": len(arr) / sr * 1000.0,
        "s0": float(arr[0]) if len(arr) else 0.0,
        "peak_db": peak_db,
        "clipped": clipped,
        "dc": dc,
        "a_db": a_db,
        "low_pct": low_pct,
        "hi_pct": hi_pct,
        "centroid": centroid,
    }


def format_metrics(label: str, m: dict[str, float | int]) -> str:
    return (
        f"{label:6s} dur={m['dur_ms']:6.1f}ms s0={m['s0']:+.5f} "
        f"peak={m['peak_db']:+6.2f}dB clip={m['clipped']:2d} dc={m['dc']:+.5f} "
        f"A_rms={m['a_db']:+6.2f}dB low={m['low_pct']:4.1f}% hi={m['hi_pct']:4.1f}% "
        f"cent={m['centroid']:4.0f}Hz"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Remaster or verify shared Zombiebox WAV assets.")
    parser.add_argument("--input-dir", type=Path, default=Path("assets/audio"))
    parser.add_argument("--output-dir", type=Path, default=Path("assets/audio"))
    parser.add_argument("--dry-run", action="store_true", help="Compute metrics without writing WAV files.")
    parser.add_argument("--heavy-blasts", action="store_true", help="Remaster only the two explosion recordings with a low-frequency layer.")
    parser.add_argument("--verify", action="store_true", help="Report current WAV metrics without remastering.")
    args = parser.parse_args()

    wav_paths = sorted(args.input_dir.glob("*.wav"))
    if args.heavy_blasts:
        wav_paths = [path for path in wav_paths if path.name in BLAST_FILES]
    if not wav_paths:
        raise SystemExit(f"No .wav files found in {args.input_dir}")

    if args.verify:
        for path in wav_paths:
            _, samples = load_wav_mono16(path)
            m = measure_metrics(samples)
            print(f"{path.name:18s} {format_metrics('CURRENT', m)}")
        return 0

    args.output_dir.mkdir(parents=True, exist_ok=True)
    for path in wav_paths:
        if path.name in UNTOUCHED_FILES:
            _, samples = load_wav_mono16(path)
            m = measure_metrics(samples)
            print(f"{path.name:18s} {format_metrics('SKIP', m)}")
            continue

        _, before = load_wav_mono16(path)
        remaster = remaster_heavy_blast if args.heavy_blasts else remaster_samples
        after = remaster(path.name, before)
        # Quantize round-trip for exact output metrics.
        ceiling = 10.0 ** (SOFT_LIMIT_DBFS / 20.0)
        after_q = [
            max(-32767, min(32767, int(round(max(-ceiling, min(ceiling, v)) * 32767.0)))) / 32768.0
            for v in after
        ]
        m_before = measure_metrics(before)
        m_after = measure_metrics(after_q)
        print(f"{path.name:18s} {format_metrics('BEFORE', m_before)}")
        print(f"{'':18s} {format_metrics('AFTER', m_after)}")

        if not args.dry_run:
            save_wav_mono16(args.output_dir / path.name, after)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())

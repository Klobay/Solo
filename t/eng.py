import subprocess, sys, threading, time, numpy as np, soundcard as sc
R = 48000; spk = next(d for d in sc.all_speakers() if "hi-fi" in d.name.lower())
print("default speaker", sc.default_speaker().name, "| mic", sc.default_microphone().name, flush=True)
rng = np.random.default_rng(1); x = np.cumsum(rng.normal(size=R * 14)); x = np.diff(x, prepend=0); x *= .05 * (1 + np.sin(np.arange(len(x)) / 6000)); x = x.astype(np.float32)
p = subprocess.Popen([sys.argv[1], "--engine-only", "16"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
time.sleep(2); spk.play(x, samplerate=R); print(p.communicate(timeout=30)[0], flush=True)

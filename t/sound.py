import json, os, subprocess, sys, time, threading, warnings
import numpy as np, soundcard as sc
warnings.filterwarnings("ignore")
R = 48000
def show(*a): print(*a, flush=True)
for d in sc.all_speakers(): show("speaker", d.name, d.id)
for d in sc.all_microphones(): show("mic", d.name, d.id)
pick = lambda l, *w: next(d for d in l if all(x.lower() in d.name.lower() for x in w))
spk = pick(sc.all_speakers(), "cable input", "virtual"); mic = pick(sc.all_microphones(), "cable output", "virtual"); out = pick(sc.all_microphones(), "hi-fi")
t = np.arange(R * 14) / R
rng = np.random.default_rng(1)
m = np.zeros_like(t)
for k in range(int(14 / .35)):  # chords with a beat
    a = int(k * .35 * R); n = min(int(.5 * R), len(t) - a); e = np.exp(-np.arange(n) / (.15 * R))
    for f in rng.choice([110, 147, 165, 220, 294, 330, 440, 587, 880, 1760, 3520], 4): m[a:a+n] += e * np.sin(2*np.pi*f*t[:n])
    m[a:a+2000] += rng.normal(size=min(2000, n)) * np.exp(-np.arange(2000) / 400) * 2
m *= .25 / np.abs(m).max(); st = np.stack([m, np.roll(m, 90) * .8], 1).astype(np.float32)
db = lambda x: 20 * np.log10(np.sqrt(np.mean(x ** 2)) + 1e-9)
def rec(dev, box, key):
    with dev.recorder(samplerate=R, channels=1) as r: box[key] = r.record(numframes=R * 12)[:, 0]
exe = sys.argv[1]; folder = os.path.join(os.environ["APPDATA"], "solo"); os.makedirs(folder, exist_ok=True)
for block, noise in ((True, False), (True, True)):
    json.dump({"block_leak": block, "remove_noise": noise, "voice": 2 if noise else 0, "microphone": mic.id, "speaker": spk.id, "auto_update": False}, open(os.path.join(folder, "settings.json"), "w"))
    p = subprocess.Popen([exe], stderr=open(f"solo-{noise}.log", "w"), env={**os.environ, "RUST_LOG": "solo=debug", "SOLO_DUMP": f"out-sound/dump-{noise}.raw"}); time.sleep(5)
    box = {}; th = [threading.Thread(target=rec, args=(d, box, k), daemon=True) for d, k in ((mic, "raw"), (out, "solo"))]
    [x.start() for x in th]; time.sleep(.3); spk.play(st, samplerate=R); [x.join() for x in th]
    if len(box) < 2: p.kill(); show("no recording", open(f"solo-{noise}.log").read()[-2500:]); sys.exit(1)
    show(f"block={block}: seconds 6-11, mic hears {db(box['raw'][6*R:11*R]):.0f} dB, callers hear {db(box['solo'][6*R:11*R]):.0f} dB; seconds 1-3 callers {db(box['solo'][R:3*R]):.0f} dB; running={p.poll() is None}")
    if noise: subprocess.run(["powershell", "-File", "t/shot.ps1"])
    p.kill(); p.wait()
    show(open(f"solo-{noise}.log").read()[-14000:])
    import scipy.io.wavfile as w
    for k in box: w.write(f'out-sound/{k}-{noise}.wav', R, (box[k]*32767).astype(np.int16))

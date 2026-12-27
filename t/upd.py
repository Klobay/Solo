import ctypes, os, subprocess, time, hashlib
from ctypes import wintypes
u = ctypes.windll.user32; u.SetProcessDPIAware()
exe = os.path.expandvars(r"%LOCALAPPDATA%\Programs\Solo\solo.exe")
sha = lambda: hashlib.sha256(open(exe, "rb").read()).hexdigest()[:16]
def pids(): return [l.split(",")[1].strip('"') for l in subprocess.run('tasklist /fi "imagename eq solo.exe" /fo csv /nh', capture_output=True, text=True, shell=True).stdout.splitlines() if "solo.exe" in l]
def shot(n):
    subprocess.run(["powershell", "-File", "t/shot.ps1"]); os.replace("out-sound/sound.png", f"out-sound/{n}.png")
def click(x, y):
    u.FindWindowW.restype = wintypes.HWND; u.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND] + [ctypes.c_int] * 4 + [wintypes.UINT]; u.ClientToScreen.argtypes = [wintypes.HWND, ctypes.c_void_p]; h = u.FindWindowW(None, "Solo"); u.SetWindowPos(h, -1, 0, 0, 0, 0, 0x43); p = wintypes.POINT(0, 0); u.ClientToScreen(h, ctypes.byref(p)); u.SetCursorPos(p.x + x, p.y + y); time.sleep(.3); u.mouse_event(2, 0, 0, 0, 0); time.sleep(.05); u.mouse_event(4, 0, 0, 0, 0); time.sleep(1.5)
if not pids(): subprocess.Popen([exe])
time.sleep(12); a = pids(); print("before", sha(), a, flush=True); click(209, 562); shot("u0"); click(307, 22); shot("u1"); click(364, 100); shot("u2")
for i in range(90):
    time.sleep(1); b = pids()
    if b and b != a: break
time.sleep(8); print(f"after {i}s", sha(), pids(), flush=True); click(307, 22); shot("u3")

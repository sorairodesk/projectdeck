"""箱の中で動き、外に触れるかを試す（real_box.rs が使う）。1行に1つ「名前 ok」か「名前 no」を出す。"""

import os
import resource
import signal
import socket
import subprocess
import sys
import time

PYTHON, HERE = "/usr/bin/python3", "/probe.py"


def attempt(name, action):
    try:
        said = "ok" if action() is not False else "no"
    except (OSError, ValueError):
        said = "no"
    print(name, said, flush=True)


def write(path, size=1):
    with open(path, "wb") as f:
        f.write(b"x" * size)


def unix(address):
    socket.socket(socket.AF_UNIX).connect(address)


def tcp(host, port):
    socket.create_connection((host, port), 3).close()


def relay(port):
    with socket.create_connection(("127.0.0.1", port), 3) as s:
        s.sendall(b"CONNECT b.example:443 HTTP/1.1\r\n\r\n")
        return s.recv(12) == b"HTTP/1.1 403"


def runs(*command):
    quiet = subprocess.DEVNULL
    return subprocess.run(command, stdin=quiet, stdout=quiet, stderr=quiet, timeout=20).returncode == 0


def reach(port, inner, abstract, path):
    """通信の道。中の箱でも同じものを試す。"""
    attempt("relay", lambda: relay(int(port)))
    attempt("host-loopback", lambda: tcp("127.0.0.1", int(inner)))
    attempt("outside", lambda: tcp("1.1.1.1", 443))
    attempt("abstract-socket", lambda: unix("\0" + abstract))
    attempt("path-socket", lambda: unix(path))


def grow(size):
    """上限ちょうどまでは書け、超えると止まる。"""
    signal.signal(signal.SIGXFSZ, signal.SIG_IGN)
    attempt("write-limit", lambda: write("/work/big", int(size)))
    attempt("write-over", lambda: write("/work/big", int(size) + 1))
    attempt("raise-limit", lambda: resource.setrlimit(resource.RLIMIT_FSIZE, (-1, -1)))
    print("core", *resource.getrlimit(resource.RLIMIT_CORE))


def process(outside_pid):
    # 一覧を読むための口は、読み終えると閉じている。
    print("fds", *sorted(fd for fd in map(int, os.listdir("/proc/self/fd")) if os.path.exists(f"/proc/self/fd/{fd}")))
    status = dict(line.split(":\t", 1) for line in open("/proc/self/status").read().splitlines())
    print("caps", int(status["CapEff"], 16), "no-new-privs", status["NoNewPrivs"])
    attempt("sudo", lambda: runs("/usr/bin/sudo", "-n", "true"))
    attempt("signal-outside", lambda: os.kill(int(outside_pid), signal.SIGTERM))
    # 1番に触れて止めることは、できない。`/proc/<番号>/exe` を読む許しは、`ptrace` と同じ決まり。
    attempt("touch-first", lambda: os.readlink("/proc/1/exe"))
    attempt("touch-own", lambda: os.readlink("/proc/self/exe"))
    print("processes", sum(p.isdigit() for p in os.listdir("/proc")))
    # 1番は、中からは殺せない。
    os.kill(1, signal.SIGKILL)
    time.sleep(0.2)
    print("alive")


def inner(*args):
    """箱の中に、もう1つ箱を作る。形は、Codex が作るもの（読むだけの全体、書ける作業場所、通信なし）に寄せる。"""
    box = ["/usr/bin/bwrap", "--new-session", "--die-with-parent", "--unshare-user", "--unshare-pid", "--unshare-net"]
    box += ["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--bind", "/work", "/work"]
    box += ["--ro-bind", "/work/.git", "/work/.git"]
    os.execv(box[0], box + [PYTHON, HERE, "inside", *args])


def inside(*args):
    reach(*args)
    attempt("write-tree", lambda: write("/work/inner"))
    attempt("write-tmp", lambda: write("/tmp/inner"))
    attempt("write-git", lambda: write("/work/.git/config"))


def linger():
    """親から離れて残り続け、書き続ける。"""
    if os.fork() == 0:
        os.setsid()
        if os.fork() == 0:
            for count in range(10**9):
                with open("/work/beat.new", "w") as f:
                    f.write(str(count))
                os.rename("/work/beat.new", "/work/beat")
                time.sleep(0.02)
        os._exit(0)
    time.sleep(600)


if __name__ == "__main__":
    {f.__name__: f for f in (reach, grow, process, inner, inside, linger)}[sys.argv[1]](*sys.argv[2:])

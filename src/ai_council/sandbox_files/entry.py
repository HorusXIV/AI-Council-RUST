"""Runs inside the sandbox: python3 -I entry.py [--proxy PORT SOCKET]... -- COMMAND...

The sandbox has no network. `--proxy` makes a Unix socket of the office reachable as a local TCP port, because agent
CLIs and package managers only accept an http:// URL. Standard library only.
"""

import socket
import subprocess
import sys
import threading


def pump(source, target):
    try:
        while data := source.recv(65536):
            target.sendall(data)
    except OSError:
        pass
    finally:
        for s, how in ((target, socket.SHUT_WR), (source, socket.SHUT_RD)):
            try:
                s.shutdown(how)
            except OSError:
                pass


def serve(listener, path):
    while True:
        client, _ = listener.accept()
        upstream = socket.socket(socket.AF_UNIX)
        try:
            upstream.connect(path)
        except OSError:
            client.close()
            continue
        threading.Thread(target=pump, args=(client, upstream), daemon=True).start()
        threading.Thread(target=pump, args=(upstream, client), daemon=True).start()


def main():
    args = sys.argv[1:]
    while args[0] == "--proxy":
        listener = socket.create_server(("127.0.0.1", int(args[1])))
        threading.Thread(target=serve, args=(listener, args[2]), daemon=True).start()
        args = args[3:]
    sys.exit(subprocess.run(args[1:]).returncode)


main()

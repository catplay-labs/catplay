"""Local Unix socket for JSON control commands; audio never travels here."""
from dataclasses import dataclass, field
import json
from pathlib import Path
import queue
import socket
import threading


@dataclass
class Request:
    command: dict
    done: threading.Event = field(default_factory=threading.Event)
    response: dict = field(default_factory=dict)


class ControlServer:
    def __init__(self, path, log):
        self.path, self.log = Path(path), log
        if self.path.exists():
            raise FileExistsError(f"control path already exists: {self.path}; remove an old socket explicitly")
        self.requests = queue.Queue(maxsize=64)
        self.stopping = threading.Event()
        self.failure = None
        self.socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            self.socket.bind(str(self.path))
            self.path.chmod(0o600)
            self.socket.listen(4)
            self.socket.settimeout(0.2)
        except Exception:
            self.socket.close()
            raise
        self.thread = threading.Thread(target=self._serve, name="HU-control", daemon=True)
        self.thread.start()
        self.log.event("control_listening", path=str(path), command_queue_limit=64)

    def _serve(self):
        try:
            while not self.stopping.is_set():
                # select avoids treating normal idle polls as caught exceptions.
                import select
                ready, _, _ = select.select([self.socket], [], [], 0.2)
                if not ready:
                    continue
                connection, _ = self.socket.accept()
                with connection:
                    try:
                        connection.settimeout(3)
                        data = bytearray()
                        while b"\n" not in data:
                            chunk = connection.recv(4096)
                            if not chunk:
                                raise ValueError("control command ended before newline")
                            data.extend(chunk)
                            if len(data) > 16384:
                                raise ValueError("control command exceeds 16 KiB")
                        command = json.loads(data.split(b"\n", 1)[0])
                        if not isinstance(command, dict) or not isinstance(command.get("command"), str):
                            raise ValueError("control request must be an object with command string")
                        request = Request(command)
                        self.requests.put_nowait(request)
                        if not request.done.wait(3):
                            raise TimeoutError("session did not process control request within 3 seconds")
                        connection.sendall(json.dumps(request.response).encode() + b"\n")
                    except Exception as exc:
                        self.log.error("receive/execute local HU control command", exc)
                        # Client I/O can fail again; the outer handler logs and stops the server.
                        connection.sendall(json.dumps({"ok": False, "error": str(exc)}).encode() + b"\n")
        except Exception as exc:
            self.failure = exc
            self.log.error("serve HU control socket", exc)

    def drain(self, handler):
        if self.failure:
            raise RuntimeError("HU control server failed") from self.failure
        while not self.requests.empty():
            request = self.requests.get_nowait()
            try:
                request.response = {"ok": True, "result": handler(request.command)}
            except (ValueError, KeyError, TypeError, IndexError) as exc:
                self.log.error(f"execute HU control {request.command.get('command')!r}", exc)
                request.response = {"ok": False, "error": str(exc)}
            finally:
                request.done.set()

    def close(self):
        self.stopping.set()
        self.thread.join(timeout=4)
        if self.thread.is_alive():
            raise RuntimeError("HU control thread did not stop")
        self.socket.close()
        self.path.unlink()


def send_command(path, command):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.settimeout(5)
        connection.connect(path)
        connection.sendall(json.dumps(command).encode() + b"\n")
        response = bytearray()
        while b"\n" not in response:
            data = connection.recv(65536)
            if not data:
                raise EOFError("HU control socket closed without response")
            response.extend(data)
            if len(response) > 1024 * 1024:
                raise ValueError("HU control response exceeds 1 MiB")
        result = json.loads(response.split(b"\n", 1)[0])
        if not result["ok"]:
            raise RuntimeError(result["error"])
        return result

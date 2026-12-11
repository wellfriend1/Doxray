"""Run one leased Doxray native job against a coordinator over HTTP(S)."""

import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tarfile
import tempfile
import threading
import time
from urllib.parse import urlsplit


ARTIFACTS = ("report.json", "evidence.json")

class TemporaryCoordinatorError(RuntimeError):
    pass

class LeaseLost(Exception):
    pass


class Worker:
    def __init__(self, base, token):
        self.url = urlsplit(base)
        if (
            self.url.scheme not in {"https", "http"} or not self.url.hostname
            or self.url.username or self.url.password or self.url.query or self.url.fragment
            or (self.url.scheme == "http" and self.url.hostname not in {"localhost", "127.0.0.1", "::1"})
        ):
            raise ValueError("Use a workspace HTTPS URL, or loopback HTTP through a private tunnel.")
        if not 32 <= len(token) <= 256 or not token.isascii() or not token.isprintable() or " " in token:
            raise ValueError("The worker token must be 32–256 printable ASCII characters.")
        self.authorization = f"Bearer {token}"
        self.base = self.url.path.rstrip("/") + "/v1/native-worker/"

    def request(self, method, path, body=None, destination=None, expected=None):
        for attempt in range(3):
            try:
                return self.exchange(method, path, body, destination, expected)
            except (OSError, http.client.HTTPException, TemporaryCoordinatorError):
                if destination is not None:
                    destination.unlink(missing_ok=True)
                if attempt == 2:
                    raise
                if body is not None and not isinstance(body, dict):
                    body.seek(0)
                time.sleep(2 ** attempt)

    def exchange(self, method, path, body, destination, expected):
        connection_class = http.client.HTTPSConnection if self.url.scheme == "https" else http.client.HTTPConnection
        timeout = 10 if path.endswith("/renew") else 45
        connection = connection_class(self.url.hostname, self.url.port, timeout=timeout)
        headers = {"Authorization": self.authorization}
        if isinstance(body, dict):
            headers["Content-Type"] = "application/json"
            body = json.dumps(body).encode()
        elif body is not None:
            headers["Content-Type"] = "application/x-tar"
            headers["Content-Length"] = str(os.fstat(body.fileno()).st_size)
        try:
            connection.request(method, self.base + path, body, headers)
            with connection.getresponse() as response:
                if response.status == 204:
                    return None
                if response.status in {408, 429, 500, 502, 503, 504}:
                    raise TemporaryCoordinatorError(f"Coordinator returned HTTP {response.status}")
                if response.status == 409 and path != "claim":
                    raise LeaseLost("Native lease expired or was replaced")
                if response.status != 200:
                    raise RuntimeError(f"Coordinator returned HTTP {response.status}")
                if destination is not None:
                    sha256, size = expected
                    digest = hashlib.sha256()
                    received = 0
                    with destination.open("xb") as output:
                        while data := response.read(1 << 20):
                            received += len(data)
                            if received > size:
                                raise RuntimeError("Object exceeds its declared length")
                            digest.update(data)
                            output.write(data)
                    if received != size:
                        raise TemporaryCoordinatorError("Coordinator transfer ended early")
                    if digest.hexdigest() != sha256:
                        raise RuntimeError("Coordinator object failed verification")
                    return None
                payload = response.read((8 << 20) + 1)
                if len(payload) > 8 << 20:
                    raise RuntimeError("Coordinator response exceeds the worker limit")
                return json.loads(payload)["result"]
        finally:
            connection.close()

    def run(self, binary, scratch=None, password_dir=None, office_password_dir=None):
        lease = self.request("POST", "claim", {"claim": secrets.token_hex(16)})
        if lease is None:
            return False
        fence = lease["fence"]
        stopped = threading.Event()
        lost = threading.Event()

        def renew():
            while not stopped.wait(30):
                try:
                    if self.request("POST", f"{fence}/renew", {}) is None:
                        raise RuntimeError("Coordinator did not renew the lease")
                except (OSError, http.client.HTTPException, LeaseLost, RuntimeError, ValueError):
                    lost.set()
                    return

        heartbeat = threading.Thread(target=renew, daemon=True)
        heartbeat.start()
        try:
            self.process(fence, binary, lost, scratch, password_dir, office_password_dir)
            return True
        finally:
            stopped.set()
            heartbeat.join()

    def process(self, fence, binary, lost, scratch, password_dir, office_password_dir):
        inputs = self.request("GET", f"{fence}/inputs")
        with tempfile.TemporaryDirectory(prefix="doxray-worker-", dir=scratch) as directory:
            stage = Path(directory)
            run = stage / "workspace"
            for name in ["objects", "admissions", "runtime-v1"]:
                (run / name).mkdir(parents=True)
            (run / "manifest.json").write_text(json.dumps(inputs["manifest"]), encoding="utf-8")
            (run / "runtime-v1/scope.json").write_text(json.dumps(inputs["scope"]), encoding="utf-8")
            for batch in inputs["batches"]:
                first = batch[0]["occurrence"]
                if not isinstance(first, int) or not 1 <= first <= 256:
                    raise RuntimeError("Invalid first occurrence in a sealed input batch")
                (run / "admissions" / f"{first:020}.json").write_text(json.dumps(batch), encoding="utf-8")
                for receipt in batch:
                    source = receipt["source"]
                    if source is None:
                        continue
                    sha256, size = source["sha256"], source["bytes"]
                    if not re.fullmatch("[0-9a-f]{64}", sha256) or not 0 <= size <= 1_000_000_000:
                        raise RuntimeError("Invalid immutable source description")
                    path = run / "objects" / sha256
                    if not path.exists():
                        self.request("GET", f"{fence}/objects/{int(receipt['occurrence'])}", destination=path, expected=(sha256, size))
                    if lost.is_set():
                        raise LeaseLost("Worker lost the lease during download")
            env = {key: value for key, value in os.environ.items() if not key.startswith("DOXRAY_")}
            env["DOXRAY_LEGACY_READER"] = str(binary)
            if password_dir is not None:
                env["DOXRAY_PDF_PASSWORD_DIR"] = str(password_dir)
            if office_password_dir is not None:
                env["DOXRAY_OFFICE_PASSWORD_DIR"] = str(office_password_dir)
            with subprocess.Popen([binary, "workspace", run, "publish"], env=env, stdout=subprocess.DEVNULL) as child:
                while child.poll() is None:
                    if lost.wait(0.25):
                        child.kill()
                        raise LeaseLost("Worker lost the lease during processing")
                if child.returncode:
                    raise RuntimeError("Native processing did not complete")
            output = stage / "publication.tar"
            with tarfile.open(output, "w", format=tarfile.USTAR_FORMAT) as bundle:
                for name in ARTIFACTS:
                    bundle.add(run / "revisions/00000000000000000001" / name, arcname=name, recursive=False)
            if lost.is_set():
                raise LeaseLost("Worker lost the lease before publication")
            with output.open("rb") as body:
                publication = self.request("POST", f"{fence}/publish", body)
            print(json.dumps(publication))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workspace_url")
    parser.add_argument("binary", type=Path)
    parser.add_argument("token_file", type=Path)
    parser.add_argument("--scratch", type=Path)
    parser.add_argument("--pdf-password-dir", type=Path)
    parser.add_argument("--office-password-dir", type=Path)
    parser.add_argument("--poll-seconds", type=int, help="continue waiting for work every N seconds")
    args = parser.parse_args()
    if args.poll_seconds is not None and not 1 <= args.poll_seconds <= 3600:
        parser.error("--poll-seconds must be between 1 and 3600")
    try:
        with args.token_file.open(encoding="ascii") as token_file:
            token = token_file.read(259).removesuffix("\n")
        worker = Worker(args.workspace_url, token)
        while True:
            try:
                worker.run(args.binary.resolve(), args.scratch, args.pdf_password_dir, args.office_password_dir)
            except (OSError, http.client.HTTPException, LeaseLost, TemporaryCoordinatorError):
                if args.poll_seconds is None:
                    raise
            if args.poll_seconds is None:
                break
            time.sleep(args.poll_seconds)
    except KeyboardInterrupt:
        return
    except (OSError, http.client.HTTPException, LeaseLost, RuntimeError, ValueError) as error:
        parser.exit(1, f"native worker: {error}\n")


if __name__ == "__main__":
    main()

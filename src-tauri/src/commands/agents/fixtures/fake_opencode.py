"""A fake `opencode` CLI for the adapter tests, driven by files in its own directory.

`--version` prints `version`. `serve` and `acp` record their arguments, folder and environment in
`launches.jsonl` and answer HTTP on `--port` behind the password they were given: `sessions.json`
for `/session`, `messages.json` for `/session/<id>/message`, logging each request in
`requests.jsonl`. `acp` also plays `agent.jsonl`: for each request it reads, it writes the
recorded lines up to and including the answer with the same id.
"""

import base64
import json
import os
import sys
import threading
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
RECORDED_ENV = [
    "OPENCODE_SERVER_PASSWORD",
    "OPENCODE_SERVER_USERNAME",
    "OPENCODE_ENABLE_QUESTION_TOOL",
    "OPENCODE_CONFIG_CONTENT",
]


def path(name):
    return os.path.join(HERE, name)


def append(name, value):
    with open(path(name), "a") as file:
        file.write(json.dumps(value) + "\n")


def read_json(name):
    with open(path(name)) as file:
        return json.load(file)


class Api(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        url = urllib.parse.urlparse(self.path)
        expected = "Basic " + base64.b64encode(
            ("opencode:" + os.environ.get("OPENCODE_SERVER_PASSWORD", "")).encode()
        ).decode()
        if self.headers.get("Authorization") != expected:
            return self.answer(401, {"error": "unauthorized"})
        if url.path == "/global/health":
            return self.answer(200, {"healthy": True})
        append("requests.jsonl", {"path": url.path, "query": urllib.parse.parse_qs(url.query)})
        if url.path == "/session":
            return self.answer(200, read_json("sessions.json"))
        if url.path.startswith("/session/") and url.path.endswith("/message"):
            return self.answer(200, read_json("messages.json"))
        self.answer(404, {"error": "not found"})

    def answer(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def serve_http(args):
    port = int(args[args.index("--port") + 1])
    server = ThreadingHTTPServer(("127.0.0.1", port), Api)
    threading.Thread(target=server.serve_forever, daemon=True).start()


def play_agent():
    with open(path("agent.jsonl")) as file:
        recorded = [line.strip() for line in file if line.strip()]
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        while recorded:
            reply = recorded.pop(0)
            sys.stdout.write(reply + "\n")
            sys.stdout.flush()
            message = json.loads(reply)
            if message.get("id") == request["id"] and "method" not in message:
                break


def main():
    args = sys.argv[1:]
    if args == ["--version"]:
        with open(path("version")) as file:
            print(file.read().strip())
        return
    append(
        "launches.jsonl",
        {
            "args": args,
            "cwd": os.getcwd(),
            "env": {name: os.environ.get(name) for name in RECORDED_ENV},
        },
    )
    serve_http(args)
    if args[0] == "acp":
        play_agent()
    else:
        threading.Event().wait()


main()

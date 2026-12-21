"""A fake `grok` CLI for the adapter tests, driven by files in its own directory.

Each launch records its arguments, folder and folder-trust setting in `launches.jsonl`. `agent stdio` answers ACP: every
request is logged in `requests.jsonl`, and the agent first asks the client something of its own
under the same id, as Grok does. `answers.json` maps a method to the session updates sent before
its answer (`updates`) and the answer itself (`result` or `error`); a method it does not name gets
an empty result.
"""

import json
import os
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))


def path_of(name):
    return os.path.join(HERE, name)


def append(name, value):
    with open(path_of(name), "a") as file:
        file.write(json.dumps(value) + "\n")


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def answers():
    if not os.path.exists(path_of("answers.json")):
        return {}
    with open(path_of("answers.json")) as file:
        return json.load(file)


def serve():
    planned = answers()
    for line in sys.stdin:
        request = json.loads(line)
        if "id" not in request:
            continue
        append("requests.jsonl", request)
        send({"jsonrpc": "2.0", "id": request["id"], "method": "_x.ai/settings/update", "params": {}})
        answer = planned.get(request["method"], {})
        session = request.get("params", {}).get("sessionId")
        for update in answer.get("updates", []):
            send({"jsonrpc": "2.0", "method": "session/update",
                  "params": {"sessionId": session, "update": update}})
        reply = {"jsonrpc": "2.0", "id": request["id"]}
        if "error" in answer:
            reply["error"] = answer["error"]
        else:
            reply["result"] = answer.get("result", {})
        send(reply)


def log_in():
    """Prints `answers.json`'s `login` lines on stderr, as `grok login` does, and exits with its
    `exit` code (0 by default); `hang` waits forever instead of exiting."""
    answer = answers().get("login", {})
    for line in answer.get("lines", []):
        print(line, file=sys.stderr, flush=True)
    if answer.get("hang"):
        time.sleep(3600)
    sys.exit(answer.get("exit", 0))


def main():
    args = sys.argv[1:]
    append("launches.jsonl", {
        "args": args, "cwd": os.getcwd(), "folderTrust": os.environ.get("GROK_FOLDER_TRUST"),
    })
    if args[-2:] == ["agent", "stdio"]:
        serve()
    elif args[-1:] == ["login"]:
        log_in()


main()

"""Fake CLIs of every supported agent for the conformance tests.

`fake_agents.py <agent> <arguments>` speaks that agent's own protocol, and all of them behave the
same, as the text of each message says:

  wait         say "holding" and keep the turn open until it is interrupted or steered
  pause        say "holding" and finish once the file `release` exists
  refuse       refuse the turn
  crash        end the process in the middle of the turn
  garble       write lines that are not messages before replying
  run <text>   run a command if the session's permissions let it
  edit <text>  edit a file if the session's permissions let it

Any other message is answered with "did <text>", or with a JSON verdict when the session is held to
a schema. Finished turns are kept in `conversations/<id>.json` next to this file, and each message
the agent receives is logged in `messages.jsonl` with the model and effort it runs with, and whether
it came while a turn was running.
"""

import fnmatch
import json
import os
import sys
import threading
import time
import uuid

import fake_opencode

HERE = os.path.dirname(os.path.abspath(__file__))
CONVERSATIONS = os.path.join(HERE, "conversations")
MODELS = ["basic", "smart"]
# Every agent lists it and refuses to run it.
LOCKED = "locked"
OFFERED = MODELS + [LOCKED]
EFFORTS = ["low", "high"]
MODES = ["default", "plan"]
REFUSAL = "the provider refused this turn"


def refusal_of(model):
    return "the model is locked" if model == LOCKED else "unknown model " + model


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def write_whole(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    partial = path + "." + uuid.uuid4().hex
    with open(partial, "w") as file:
        file.write(text)
    os.replace(partial, path)


def conversation_path(identifier):
    return os.path.join(CONVERSATIONS, identifier + ".json")


def exists(identifier):
    return os.path.exists(conversation_path(identifier))


def load(identifier):
    with open(conversation_path(identifier)) as file:
        return json.load(file)


def save(conversation):
    write_whole(conversation_path(conversation["id"]), json.dumps(conversation))


def create(turns=(), identifier=None):
    conversation = {
        "id": identifier or str(uuid.uuid4()),
        "title": "",
        "archived": False,
        "permission": [],
        "turns": list(turns),
    }
    save(conversation)
    return conversation


def change(identifier, **fields):
    save({**load(identifier), **fields})


def turns_before(conversation, turn):
    ids = [kept["id"] for kept in conversation["turns"]]
    return conversation["turns"][: ids.index(turn)]


def own_text(parts):
    """The user's text, without the context the app sends in blocks of its own."""
    texts = [part["text"] for part in parts if part["type"] == "text"]
    return next((text for text in texts if not text.startswith("<")), "")


def images_in(parts):
    return sum(part["type"] in ("image", "localImage") for part in parts)


def matches(rule, tool, command):
    name, _, pattern = rule.partition("(")
    return name == tool and (not pattern or fnmatch.fnmatchcase(command, pattern[:-1]))


class Agent:
    def __init__(self, args):
        self.args = args
        self.conversation = None
        self.model, self.effort = MODELS[0], EFFORTS[0]
        self.mode = MODES[0]
        self.turn = None
        self.answers = {}
        self.lock = threading.Lock()

    def run(self):
        for line in sys.stdin:
            with self.lock:
                self.handle(json.loads(line))

    def receive(self, turn, parts, structured=False):
        text = own_text(parts)
        self.log(text, images_in(parts))
        self.turn = {"id": turn, "text": text}
        self.start_turn()
        self.act(text, structured)

    def log(self, text, images=0):
        entry = {"text": text, "images": images, "model": self.model, "effort": self.effort, "mode": self.mode,
                 "during_turn": self.turn is not None}
        with open(os.path.join(HERE, "messages.jsonl"), "a") as file:
            file.write(json.dumps(entry) + "\n")

    def act(self, text, structured=False):
        verb, _, rest = text.partition(" ")
        if verb in ("run", "edit"):
            return self.use_tool(verb, rest)
        if verb == "wait":
            return self.say("holding")
        if verb == "pause":
            self.say("holding")
            return threading.Thread(target=self.finish_once_released, daemon=True).start()
        if verb == "refuse":
            turn, self.turn = self.turn, None
            return self.refuse(turn)
        if verb == "crash":
            print("the fake agent crashed", file=sys.stderr, flush=True)
            os._exit(3)
        if verb == "garble":
            sys.stdout.write('{"type": "assis\nnot a message\n[]\n\n')
        self.finish('{"verdict": "fine"}' if structured else "did " + text)

    def finish_once_released(self):
        while not os.path.exists(os.path.join(HERE, "release")):
            time.sleep(0.01)
        with self.lock:
            self.finish("did " + self.turn["text"])

    def use_tool(self, verb, target):
        tool = {"run": "Bash", "edit": "Edit"}[verb]
        decision = self.decide(tool, target)
        settle = lambda allowed: self.finish(("did " if allowed else "refused ") + verb + " " + target)
        if decision == "ask":
            return self.ask(target, settle)
        settle(decision == "allow")

    def finish(self, reply):
        self.say(reply)
        conversation = load(self.conversation)
        conversation["turns"].append({**self.turn, "reply": reply})
        save(conversation)
        turn, self.turn = self.turn, None
        self.end_turn(turn, reply)

    def start_turn(self):
        pass


class Claude(Agent):
    def __init__(self, args):
        super().__init__(args)
        self.messages = 0
        if "--fork-session" in args:
            source = load(self.option("--resume"))
            anchor = self.option("--resume-session-at")
            replies = [turn["id"] + "-reply" for turn in source["turns"]]
            kept = source["turns"][: replies.index(anchor) + 1]
            self.adopt(create(kept, self.option("--session-id")))
        elif "--resume" in args:
            self.conversation = self.option("--resume")
        else:
            self.conversation = self.option("--session-id")

    def option(self, name):
        return self.args[self.args.index(name) + 1]

    def rules(self, name):
        if name not in self.args:
            return []
        start = self.args.index(name) + 1
        end = next((i for i in range(start, len(self.args)) if self.args[i].startswith("--")), None)
        return self.args[start:end]

    def adopt(self, conversation):
        """Claude Code's transcript, which the app reads instead of asking for the history."""
        self.conversation = conversation["id"]
        entries, previous = [], None
        for turn in conversation["turns"]:
            reply = turn["id"] + "-reply"
            entries.append({"type": "user", "uuid": turn["id"], "parentUuid": previous, "cwd": os.getcwd(),
                            "message": {"role": "user", "content": turn["text"]}})
            entries.append({"type": "assistant", "uuid": reply, "parentUuid": turn["id"],
                            "message": {"id": reply, "content": [{"type": "text", "text": turn["reply"]}]}})
            previous = reply
        path = os.path.join(HERE, ".claude", "projects", "fake", self.conversation + ".jsonl")
        write_whole(path, "".join(json.dumps(entry) + "\n" for entry in entries))

    def handle(self, message):
        if message["type"] == "control_request":
            return self.control(message["request_id"], message["request"])
        content = message["message"]["content"]
        parts = [{"type": "text", "text": content}] if isinstance(content, str) else content
        if own_text(parts) == "/compact":
            self.log("/compact")
            send({"type": "system", "subtype": "compact_boundary", "uuid": str(uuid.uuid4())})
            return self.end_turn(None, "")
        self.receive(message["uuid"], parts, "--json-schema" in self.args)

    def control(self, identifier, request):
        response, error = {}, None
        subtype = request["subtype"]
        if subtype == "initialize":
            response = {"models": [{"value": model, "supportedEffortLevels": EFFORTS} for model in OFFERED],
                        "current_permission_mode": self.mode}
        elif subtype == "set_permission_mode" and request["mode"] not in MODES:
            error = "that mode is not allowed"
        elif subtype == "set_permission_mode":
            self.mode = request["mode"]
        elif subtype == "set_model" and request["model"] not in MODELS:
            error = refusal_of(request["model"])
        elif subtype == "set_model":
            self.model = request["model"]
        elif subtype == "apply_flag_settings":
            self.effort = request["settings"]["effortLevel"]
        elif subtype == "get_settings":
            response = {"applied": {"model": self.model, "effort": self.effort}}
        elif subtype == "rename_session":
            change(self.conversation, title=request["title"])
        outcome = {"subtype": "error", "error": error} if error else {"subtype": "success", "response": response}
        send({"type": "control_response", "response": {"request_id": identifier, **outcome}})
        if subtype == "interrupt" and self.turn:
            self.turn = None
            send({"type": "result", "subtype": "error_during_execution", "is_error": True,
                  "terminal_reason": "aborted_streaming"})

    def decide(self, tool, command):
        if any(matches(rule, tool, command) for rule in self.rules("--disallowedTools")):
            return "deny"
        if any(matches(rule, tool, command) for rule in self.rules("--allowedTools")):
            return "allow"
        return "allow" if self.option("--permission-mode") == "auto" else "deny"

    def say(self, text):
        if "--json-schema" in self.args:
            text = "The verdict is in the structured result"
        self.messages += 1
        send({"type": "assistant", "message": {"id": "reply-" + str(self.messages),
                                               "content": [{"type": "text", "text": text}]}})

    def finish(self, reply):
        if not exists(self.conversation):
            create(identifier=self.conversation)
        super().finish(reply)

    def end_turn(self, _, reply):
        if exists(self.conversation):
            self.adopt(load(self.conversation))
        result = {"type": "result", "subtype": "success", "is_error": False, "result": reply}
        if "--json-schema" in self.args:
            result["structured_output"] = json.loads(reply)
        send(result)

    def refuse(self, _):
        send({"type": "result", "subtype": "success", "is_error": True, "result": REFUSAL})


class Codex(Agent):
    def handle(self, message):
        if "id" not in message:
            return
        self.request = message["id"]
        self.params = message.get("params") or {}
        method = message["method"]
        handler = getattr(self, method.replace("/", "_"), None)
        result = handler() if handler else {}
        if result is not None:
            send({"id": self.request, "result": result})

    def fail(self, error):
        send({"id": self.request, "error": {"code": -32600, "message": error}})

    def notify(self, method, **params):
        send({"method": method, "params": {"threadId": self.conversation, **params}})

    def item(self, kind, **fields):
        self.echo({"type": kind, "id": str(uuid.uuid4()), **fields})

    def user_item(self, turn, text):
        return {"type": "userMessage", "id": turn + "-user", "content": [{"type": "text", "text": text}]}

    def thread(self, conversation):
        return {"thread": {"id": conversation["id"], "status": {"type": "idle"}, "turns": [
            {"id": turn["id"], "items": [
                self.user_item(turn["id"], turn["text"]),
                {"type": "agentMessage", "id": turn["id"] + "-reply", "text": turn["reply"]},
            ]} for turn in conversation["turns"]
        ]}}

    def adopt(self, conversation):
        self.conversation = conversation["id"]
        return self.thread(conversation)

    def account_read(self):
        return {"account": {}}

    def model_list(self):
        efforts = [{"reasoningEffort": effort} for effort in EFFORTS]
        return {"data": [{"id": model, "supportedReasoningEfforts": efforts} for model in OFFERED]}

    def config_read(self):
        return {"config": {"model": MODELS[0], "model_reasoning_effort": EFFORTS[0]}}

    def skills_list(self):
        return {"data": []}

    def thread_start(self):
        return self.adopt(create())

    def thread_resume(self):
        if not exists(self.params["threadId"]):
            return self.fail("no conversation " + self.params["threadId"])
        return self.adopt(load(self.params["threadId"]))

    def thread_fork(self):
        source = load(self.params["threadId"])
        ids = [turn["id"] for turn in source["turns"]]
        return self.adopt(create(source["turns"][: ids.index(self.params["lastTurnId"]) + 1]))

    def thread_name_set(self):
        change(self.params["threadId"], title=self.params["name"])
        return {}

    def thread_archive(self):
        change(self.params["threadId"], archived=True)
        return {}

    def open_turn(self, turn):
        self.turn = turn
        send({"id": self.request, "result": {"turn": {"id": turn["id"]}}})
        self.notify("turn/started", turn={"id": turn["id"]})

    def turn_start(self):
        self.model = self.params.get("model", self.model)
        self.effort = self.params.get("effort", self.effort)
        self.mode = self.params.get("collaborationMode", {}).get("mode", self.mode)
        self.read_only = self.params["sandboxPolicy"]["type"] == "readOnly"
        self.unattended = self.params["approvalPolicy"] == "never"
        if self.model not in MODELS:
            return self.fail(refusal_of(self.model))
        self.receive(str(uuid.uuid4()), self.params["input"], "outputSchema" in self.params)

    def start_turn(self):
        self.open_turn(self.turn)
        self.echo(self.user_item(self.turn["id"], self.turn["text"]))

    def echo(self, item):
        for method in ("item/started", "item/completed"):
            self.notify(method, turnId=self.turn["id"], item=item)

    def turn_steer(self):
        if not self.turn or self.params["expectedTurnId"] != self.turn["id"]:
            return self.fail("no turn to steer")
        text = own_text(self.params["input"])
        self.log(text)
        send({"id": self.request, "result": {"turnId": self.turn["id"]}})
        self.echo(self.user_item(str(uuid.uuid4()), text))
        self.act(text)

    def turn_interrupt(self):
        send({"id": self.request, "result": {}})
        self.complete("interrupted")

    def complete(self, status):
        turn, self.turn = self.turn, None
        self.notify("turn/completed", turn={"id": turn["id"], "status": status})

    def thread_compact_start(self):
        self.log("/compact")
        self.open_turn({"id": str(uuid.uuid4())})
        self.item("contextCompaction")
        self.complete("completed")

    def review_start(self):
        self.open_turn({"id": str(uuid.uuid4())})
        self.item("exitedReviewMode", review="did review")
        self.complete("completed")

    def decide(self, tool, _):
        blocked = tool == "Edit" and self.read_only
        return "allow" if self.unattended and not blocked else "deny"

    def say(self, text):
        self.item("agentMessage", text=text)

    def end_turn(self, turn, _):
        self.notify("turn/completed", turn={"id": turn["id"], "status": "completed"})

    def refuse(self, turn):
        failed = {"id": turn["id"], "status": "failed", "error": {"message": REFUSAL}}
        self.notify("turn/completed", turn=failed)


class Acp(Agent):
    def handle(self, message):
        if "method" not in message:
            outcome = message["result"]["outcome"]
            return self.answers.pop(message["id"])(outcome.get("optionId") == "once")
        method, self.params = message["method"], message.get("params", {})
        if method == "session/cancel":
            if self.turn:
                self.turn = None
                self.reply(self.prompt, {"stopReason": "cancelled"})
            return
        self.request = message["id"]
        handler = getattr(self, method.replace("_x.ai/", "").replace("/", "_"))
        result = handler()
        if result is not None:
            self.reply(self.request, result)

    def reply(self, request, result):
        send({"jsonrpc": "2.0", "id": request, "result": result})

    def fail(self, error):
        send({"jsonrpc": "2.0", "id": self.request, "error": {"code": -32603, "message": error}})

    def update(self, kind, message, text, **fields):
        update = {"sessionUpdate": kind, "messageId": message, "content": {"type": "text", "text": text}, **fields}
        send({"jsonrpc": "2.0", "method": "session/update",
              "params": {"sessionId": self.conversation, "update": update}})

    def initialize(self):
        return {"agentCapabilities": {"loadSession": True, "promptCapabilities": {"image": True}}}

    def settings(self):
        def select(name, category, current, values):
            return {"id": name, "category": category, "type": "select", "currentValue": current,
                    "options": [{"value": value} for value in values]}
        return {"configOptions": [select("model", "model", self.model, OFFERED),
                                  select("effort", "thought_level", self.effort, EFFORTS),
                                  select("mode", "mode", self.mode, MODES)]}

    def adopt(self, conversation):
        self.conversation = conversation["id"]
        self.auto = self.params.get("_meta", {}).get("autoMode")
        return {"sessionId": self.conversation, **self.settings()}

    def session_new(self):
        return self.adopt(create())

    def session_load(self):
        if not exists(self.params["sessionId"]):
            return self.fail("no conversation " + self.params["sessionId"])
        conversation = load(self.params["sessionId"])
        adopted = self.adopt(conversation)
        for index, turn in enumerate(conversation["turns"]):
            meta = {"messageId": turn["id"], "promptIndex": index}
            self.update("user_message_chunk", turn["id"], turn["text"], _meta=meta)
            self.update("agent_message_chunk", turn["id"] + "-reply", turn["reply"])
        return adopted

    def session_set_config_option(self):
        if self.params["value"] == LOCKED:
            return self.fail(refusal_of(LOCKED))
        setattr(self, self.params["configId"], self.params["value"])
        return self.settings()

    def session_prompt(self):
        self.prompt = self.request
        parts = self.params["prompt"]
        if own_text(parts) == "/compact":
            self.log("/compact")
            return {"stopReason": "end_turn"}
        structured = any(part.get("text", "").startswith("<result-schema>") for part in parts)
        self.receive(str(uuid.uuid4()), parts, structured)

    def ask(self, command, settle):
        identifier = str(uuid.uuid4())
        self.answers[identifier] = settle
        send({"jsonrpc": "2.0", "id": identifier, "method": "session/request_permission", "params": {
            "sessionId": self.conversation,
            "toolCall": {"toolCallId": identifier, "kind": "execute", "rawInput": {"command": command}},
            "options": [{"optionId": "once", "kind": "allow_once", "name": "Allow"},
                        {"optionId": "no", "kind": "reject_once", "name": "Reject"}],
        }})

    def say(self, text):
        self.update("agent_message_chunk", str(uuid.uuid4()), text)

    def end_turn(self, turn, _):
        self.reply(self.prompt, {"stopReason": "end_turn", "_meta": {"promptId": turn["id"]}})

    def refuse(self, _):
        self.fail(REFUSAL)


class Grok(Acp):
    def session_rename(self):
        change(self.params["sessionId"], title=self.params["title"])
        return {}

    def session_fork(self):
        source = load(self.params["sourceSessionId"])
        return {"newSessionId": create(source["turns"][: self.params["targetPromptIndex"] + 1])["id"]}

    def rules(self, name):
        return [self.args[i + 1] for i, arg in enumerate(self.args) if arg == name]

    def decide(self, tool, command):
        if any(matches(rule, tool, command) for rule in self.rules("--deny")):
            return "deny"
        if any(matches(rule, tool, command) for rule in self.rules("--allow")) or self.auto:
            return "allow"
        return "ask"


class OpenCode(Acp):
    def decide(self, tool, command):
        decision = "ask" if tool == "Bash" else "allow"
        for rule in load(self.conversation)["permission"]:
            if rule["permission"] == tool.lower() and fnmatch.fnmatchcase(command, rule["pattern"]):
                decision = rule["action"]
        return decision


class OpenCodeApi(fake_opencode.Api):
    def target(self):
        """The conversation the path names, and what it asks of it."""
        path, body = self.record()
        parts = path.strip("/").split("/")
        known = len(parts) > 1 and parts[0] == "session" and exists(parts[1])
        return (load(parts[1]) if known else None), parts[-1], body

    def do_GET(self):
        if not self.authorized():
            return
        if self.path == "/global/health":
            return self.answer(200, {"healthy": True})
        if self.path == "/event":
            return self.stream_events()
        conversation, asked, _ = self.target()
        if asked == "message":
            return self.answer(200, [message for turn in conversation["turns"] for message in (
                {"info": {"id": turn["id"], "role": "user"}, "parts": [{"type": "text"}]},
                {"info": {"id": turn["id"] + "-reply", "role": "assistant"}, "parts": [{"type": "text"}]},
            )])
        self.answer(200, conversation or [])

    def do_PATCH(self):
        if not self.authorized():
            return
        conversation, _, body = self.target()
        conversation["title"] = body.get("title", conversation["title"])
        conversation["archived"] = "archived" in body.get("time", {})
        conversation["permission"] += body.get("permission", [])
        save(conversation)
        self.answer(200, conversation)

    def do_POST(self):
        if not self.authorized():
            return
        conversation, _, body = self.target()
        kept = turns_before(conversation, body["messageID"])
        self.answer(200, create([{**turn, "id": str(uuid.uuid4())} for turn in kept]))


VERSIONS = {"claude": "2.1.295", "opencode": "1.18.0"}
AGENTS = {"claude": Claude, "codex": Codex, "opencode": OpenCode, "grok": Grok}


def main():
    name, args = sys.argv[1], sys.argv[2:]
    if args == ["--version"]:
        print(VERSIONS[name])
        return
    if name == "opencode":
        fake_opencode.serve_http(args, OpenCodeApi)
        if args[0] == "serve":
            while True:
                time.sleep(3600)
    AGENTS[name](args).run()


main()

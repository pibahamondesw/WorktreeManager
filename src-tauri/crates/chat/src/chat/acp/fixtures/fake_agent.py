import json
import sys

SESSION = "ses_fake"
state = {"model": "small", "effort": None, "mode": "build", "turns": 0}


def emit(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def update(params):
    emit({"method": "session/update", "params": {"sessionId": SESSION, "update": params}})


def config_options():
    options = [
        {"id": "model", "name": "Model", "category": "model", "type": "select",
         "currentValue": state["model"],
         "options": [{"value": "small", "name": "Small"}, {"value": "large", "name": "Large"},
                     {"value": "stuck", "name": "Stuck"}]},
        {"id": "mode", "name": "Mode", "category": "mode", "type": "select",
         "currentValue": state["mode"],
         "options": [{"value": "build", "name": "Build"}, {"value": "plan", "name": "Plan"}]},
    ]
    if state["model"] == "large":
        options.insert(1, {"id": "effort", "name": "Effort", "category": "thought_level",
                           "type": "select", "currentValue": state["effort"] or "low",
                           "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]})
    return options


for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    params = message.get("params", {})
    if method == "initialize":
        emit({"id": request_id, "result": {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": True, "promptCapabilities": {"image": True}}}})
    elif method == "session/new":
        emit({"id": request_id, "result": {"sessionId": SESSION, "configOptions": config_options()}})
    elif method == "session/load":
        update({"sessionUpdate": "user_message_chunk", "messageId": "msg_user_1",
                "content": {"type": "text", "text": "Earlier question"}})
        update({"sessionUpdate": "agent_message_chunk", "messageId": "msg_agent_1",
                "content": {"type": "text", "text": "Earlier answer"}})
        emit({"id": request_id, "result": {"configOptions": config_options()}})
    elif method == "session/set_config_option":
        if params["value"] == "stuck":
            continue
        state[params["configId"]] = params["value"]
        update({"sessionUpdate": "config_option_update", "configOptions": config_options()})
        emit({"id": request_id, "result": {"configOptions": config_options()}})
    elif method == "session/prompt":
        state["turns"] += 1
        turn = state["turns"]
        text = " ".join(block["text"] for block in params["prompt"] if block["type"] == "text")
        if text in ("ask", "wait"):
            state["waiting"] = request_id
        if text == "ask":
            emit({"id": 900 + turn, "method": "session/request_permission", "params": {
                "sessionId": SESSION,
                "toolCall": {"toolCallId": f"call_{turn}", "title": "rm -rf build", "kind": "execute",
                             "status": "pending", "rawInput": {"command": "rm -rf build"}},
                "options": [{"optionId": "once", "kind": "allow_once", "name": "Allow once"},
                            {"optionId": "always", "kind": "allow_always", "name": "Always allow"},
                            {"optionId": "reject", "kind": "reject_once", "name": "Reject"}]}})
            continue
        if text == "wait":
            update({"sessionUpdate": "agent_message_chunk", "messageId": f"msg_agent_{turn + 1}",
                    "content": {"type": "text", "text": "waiting"}})
            continue
        update({"sessionUpdate": "tool_call", "toolCallId": f"call_{turn}", "title": "ls",
                "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}})
        update({"sessionUpdate": "tool_call_update", "toolCallId": f"call_{turn}", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "README.md"}}]})
        update({"sessionUpdate": "agent_message_chunk", "messageId": f"msg_agent_{turn + 1}",
                "content": {"type": "text", "text": f"{state['model']} {state['mode']}: {text}"}})
        update({"sessionUpdate": "usage_update", "used": 100 * turn, "size": 1000})
        emit({"id": request_id, "result": {"stopReason": "end_turn"}})
    elif method == "session/cancel" and "waiting" in state:
        emit({"id": state.pop("waiting"), "result": {"stopReason": "cancelled"}})
    elif method is None and "waiting" in state:
        outcome = message["result"]["outcome"]
        update({"sessionUpdate": "agent_message_chunk", "messageId": "msg_permission",
                "content": {"type": "text", "text": "permission: " + outcome.get("optionId", outcome["outcome"])}})
        emit({"id": state.pop("waiting"), "result": {"stopReason": "end_turn"}})
    elif request_id is not None:
        emit({"id": request_id, "error": {"code": -32601, "message": "unknown method"}})

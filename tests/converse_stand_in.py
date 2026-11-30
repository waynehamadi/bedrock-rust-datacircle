#!/usr/bin/env python3
"""A stand-in for Amazon Bedrock's Converse API on 127.0.0.1, for an AWS SDK whose endpoint is set to
http://127.0.0.1:<port> (any credentials: the signature is not read): POST /model/<id>/converse and
/model/<id>/converse-stream, the stream in AWS's event stream encoding (application/vnd.amazon.eventstream).

It refuses with a 400 ValidationException, in Bedrock's words, what Bedrock refuses: a conversation that doesn't start with
a user message or alternate roles, toolUse or toolResult blocks with no toolConfig, a tool spec whose inputSchema.json is
no object schema, a toolUse input that is no JSON object, an assistant turn of toolUse blocks not answered one for one by
toolResult blocks (their ids) in the next user message, a toolResult with no content or a blank text.

scripted: no model behind it. The user's last text holds lines "CALL <tool> <JSON input>": the first assistant turn after
it says "Calling." and calls them all at once (in a stream, text in two deltas and each input in pieces, an empty input
as no piece at all with "nodelta" in the prompt, else as one empty piece); the next answers "DONE " and each toolResult's
content as compact text, joined by " | ". A text with no CALL line is answered "DONE no call".
Each request is a line of the log.

    converse_stand_in.py <port> <log.jsonl> scripted
"""
import json
import re
import secrets
import struct
import sys
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT, LOG, MODE = int(sys.argv[1]), sys.argv[2], sys.argv[3]
NAME = re.compile(r"^[a-zA-Z0-9_-]{1,64}$")


class Refused(Exception):
    """A request Bedrock answers with a 400 ValidationException."""


def check(body):
    messages = body.get("messages") or []
    tools = (body.get("toolConfig") or {}).get("tools")
    if not messages:
        raise Refused("The model returned the following errors: messages: field required")
    if messages[0].get("role") != "user":
        raise Refused("A conversation must start with a user message. Try again with a conversation that starts with a user message.")
    for before, message in zip(messages, messages[1:]):
        if before.get("role") == message.get("role"):
            raise Refused("A conversation must alternate between user and assistant roles. Make sure the conversation alternates "
                          "between user and assistant roles and try again.")
    for t, tool in enumerate(tools or []):
        spec = tool.get("toolSpec")
        if spec is None:
            continue
        if not NAME.match(str(spec.get("name", ""))):
            raise Refused(f"1 validation error detected: Value at 'toolConfig.tools.{t + 1}.member.toolSpec.name' failed to satisfy "
                          "constraint: Member must satisfy regular expression pattern: [a-zA-Z0-9_-]+")
        schema = (spec.get("inputSchema") or {}).get("json")
        if not isinstance(schema, dict) or schema.get("type") != "object":
            raise Refused(f"The value at toolConfig.tools.{t}.toolSpec.inputSchema.json.type must be one of the following: object.")
        if not isinstance(schema.get("properties", {}), dict):
            raise Refused(f"The format of the value at toolConfig.tools.{t}.toolSpec.inputSchema.json.properties is invalid.")
    for i, message in enumerate(messages):
        content = message.get("content")
        if not isinstance(content, list) or not content:
            raise Refused(f"The content field in the Message object at messages.{i} is empty. Add a ContentBlock object to the content "
                          "field and try again.")
        uses = [b["toolUse"] for b in content if "toolUse" in b]
        results = [b["toolResult"] for b in content if "toolResult" in b]
        if (uses or results) and not tools:
            raise Refused("The toolConfig field must be defined when using toolUse and toolResult content blocks.")
        for j, block in enumerate(content):
            if "text" in block and not str(block["text"]).strip():
                raise Refused(f"The text field in the ContentBlock object at messages.{i}.content.{j} is blank. Add text to the text "
                              "field, and try again.")
            if "toolUse" in block and not isinstance(block["toolUse"].get("input"), dict):
                raise Refused(f"The format of the value at messages.{i}.content.{j}.toolUse.input is invalid. Provide a json object "
                              "for the field and try again.")
            if "toolResult" in block:
                answer = block["toolResult"].get("content")
                if not isinstance(answer, list) or not answer:
                    raise Refused(f"The content field in the ToolResultBlock object at messages.{i}.content.{j} is empty.")
                for k, part in enumerate(answer):
                    if "text" in part and not str(part["text"]).strip():
                        raise Refused(f"The text field in the ToolResultContentBlock object at messages.{i}.content.{j}."
                                      f"toolResult.content.{k} is blank.")
                    if not any(key in part for key in ("text", "json", "image", "document", "video")):
                        raise Refused(f"The ToolResultContentBlock object at messages.{i}.content.{j}.toolResult.content.{k} has "
                                      "no content.")
        if message.get("role") != "assistant" or not uses:
            continue
        after = messages[i + 1] if i + 1 < len(messages) else None
        answered = [b["toolResult"].get("toolUseId") for b in (after or {}).get("content") or [] if "toolResult" in b]
        wanted = [u.get("toolUseId") for u in uses]
        if after is None:
            continue  # the assistant's turn last: a prefill, never sent by these runs
        missing = [w for w in wanted if w not in answered]
        if missing:
            raise Refused(f"Expected toolResult blocks at messages.{i + 1}.content for the following Ids: {', '.join(missing)}")
        if len(answered) > len(wanted) or sorted(answered) != sorted(wanted):
            raise Refused(f"The number of toolResult blocks at messages.{i + 1}.content exceeds the number of toolUse blocks of "
                          "previous turn.")


def result_text(result):
    return "".join(p["text"] if "text" in p else json.dumps(p.get("json"), separators=(",", ":")) for p in result.get("content") or [])


def scripted(body):
    messages = body["messages"]
    last = max((i for i, m in enumerate(messages) if m.get("role") == "user" and any("text" in b for b in m["content"])), default=-1)
    prompt = "".join(b.get("text", "") for b in messages[last]["content"]) if last >= 0 else ""
    calls = re.findall(r"^CALL (\w+) (.*)$", prompt, re.M)
    if not calls:
        return [{"text": "DONE no call"}], "end_turn", prompt
    after = messages[last + 1:]
    if not any(m.get("role") == "assistant" for m in after):
        return [{"text": "Calling."}] + [{"toolUse": {"toolUseId": "tooluse_" + secrets.token_urlsafe(16).replace("-", "a"),
                                                       "name": name, "input": json.loads(args)}} for name, args in calls], "tool_use", prompt
    answers = [result_text(b["toolResult"]) for m in after for b in m["content"] if "toolResult" in b]
    return [{"text": "DONE " + " | ".join(answers)}], "end_turn", prompt


def header(name, value):
    n, v = name.encode(), value.encode()
    return struct.pack(">B", len(n)) + n + b"\x07" + struct.pack(">H", len(v)) + v


def frame(event, payload):
    headers = header(":event-type", event) + header(":content-type", "application/json") + header(":message-type", "event")
    data = json.dumps(payload).encode()
    prelude = struct.pack(">II", 12 + len(headers) + len(data) + 4, len(headers))
    message = prelude + struct.pack(">I", zlib.crc32(prelude)) + headers + data
    return message + struct.pack(">I", zlib.crc32(message))


def events(blocks, stop, prompt):
    out = [frame("messageStart", {"role": "assistant"})]
    for i, block in enumerate(blocks):
        if "text" in block:
            text = block["text"]
            for piece in (text[:4], text[4:]) if len(text) > 4 else (text,):
                out.append(frame("contentBlockDelta", {"contentBlockIndex": i, "delta": {"text": piece}}))
        else:
            use = block["toolUse"]
            out.append(frame("contentBlockStart", {"contentBlockIndex": i, "start": {"toolUse": {"toolUseId": use["toolUseId"],
                                                                                                   "name": use["name"]}}}))
            raw = json.dumps(use["input"]) if use["input"] else ""
            pieces = [raw[k:k + 7] for k in range(0, len(raw), 7)] or ([] if "nodelta" in prompt else [""])
            for piece in pieces:
                out.append(frame("contentBlockDelta", {"contentBlockIndex": i, "delta": {"toolUse": {"input": piece}}}))
        out.append(frame("contentBlockStop", {"contentBlockIndex": i}))
    out.append(frame("messageStop", {"stopReason": stop}))
    out.append(frame("metadata", {"usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}, "metrics": {"latencyMs": 1}}))
    return b"".join(out)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send(self, status, data, kind, more=()):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("x-amzn-RequestId", secrets.token_hex(16))
        for key, value in more:
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        stream = self.path.endswith("/converse-stream")
        entry = {"path": self.path, "stream": stream}
        try:
            body = json.loads(raw or b"{}")
            entry["tools"] = {t["toolSpec"]["name"]: t["toolSpec"]["inputSchema"]["json"]
                              for t in (body.get("toolConfig") or {}).get("tools") or [] if "toolSpec" in t}
            entry["results"] = [{"id": b["toolResult"].get("toolUseId"), "text": result_text(b["toolResult"])[:200],
                                 **({"status": b["toolResult"]["status"]} if "status" in b["toolResult"] else {})}
                                for m in body.get("messages") or [] for b in m.get("content") or [] if "toolResult" in b]
            check(body)
        except (Refused, ValueError, KeyError, TypeError, AttributeError) as refused:
            entry["refused"] = str(refused)
            with open(LOG, "a") as f:
                f.write(json.dumps(entry) + "\n")
            self.send(400, json.dumps({"message": str(refused)}).encode(), "application/json",
                      [("x-amzn-ErrorType", "ValidationException:http://internal.amazon.com/coral/com.amazon.bedrock/")])
            return
        try:
            blocks, stop, prompt = scripted(body)
        except Exception as error:  # the model's failure, seen in the log and in the answer
            blocks, stop, prompt = [{"text": f"stand-in error: {error}"}], "end_turn", ""
        entry.update(calls=[b["toolUse"] for b in blocks if "toolUse" in b], text="".join(b.get("text", "") for b in blocks)[:300])
        with open(LOG, "a") as f:
            f.write(json.dumps(entry) + "\n")
        if stream:
            self.send(200, events(blocks, stop, prompt), "application/vnd.amazon.eventstream")
            return
        answer = {"output": {"message": {"role": "assistant", "content": blocks}}, "stopReason": stop,
                  "usage": {"inputTokens": 1, "outputTokens": 1, "totalTokens": 2}, "metrics": {"latencyMs": 1}}
        self.send(200, json.dumps(answer).encode(), "application/json")


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()

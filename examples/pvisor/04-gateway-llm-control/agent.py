#!/usr/bin/env python3
import json
import os
import urllib.request

from dialogue_fixture import REPLIES, TURNS

base_url = os.environ["OPENAI_BASE_URL"].rstrip("/")
messages = []
call_ids = set()
for user_text, expected in zip(TURNS, REPLIES, strict=True):
    messages.append({"role": "user", "content": user_text})
    request = urllib.request.Request(
        f"{base_url}/chat/completions",
        data=json.dumps({"model": "mock-model", "messages": messages}).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        call_id = response.headers["x-pvisor-call-id"]
        assert response.status == 200 and call_id and call_id not in call_ids
        call_ids.add(call_id)
        assistant_text = json.load(response)["choices"][0]["message"]["content"]
        assert assistant_text == expected
    messages.append({"role": "assistant", "content": assistant_text})

"""Exercise the local stdio adapter with mcp==1.30.0 and a disposable collection."""
import asyncio
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client


async def check(binary, work):
    note = work / "vote"
    note.write_text("Approval was not recorded.", encoding="utf-8")
    store = work / "collection"
    cmd = [binary, "--store", store]
    pin = json.loads(subprocess.check_output(
        [*cmd, "collection", "create", "vote", note]))["catalog_blake3"]
    agent = Path(__file__).resolve().parents[1] / "examples" / "agent.py"
    server = StdioServerParameters(
        command=sys.executable,
        args=["-B", str(agent), "--binary", str(binary), "--store", str(store),
              "--pin", pin, "--collection", "--mcp"],
        env={k: os.environ[k] for k in ("PYTHONPATH", "TMPDIR", "TMP", "TEMP") if k in os.environ},
    )
    async with stdio_client(server) as (rd, wr), ClientSession(rd, wr) as client:
        await client.initialize()
        tools = (await client.list_tools()).tools
        if sorted(t.name for t in tools) != ["compare_sources", "find_evidence", "verify_evidence"]:
            raise RuntimeError("unexpected MCP tool list")
        if not all(t.outputSchema for t in tools):
            raise RuntimeError("missing MCP output schema")

        async def call(name, **args):
            reply = await client.call_tool(name, args)
            data = reply.structuredContent
            if (reply.isError or not data or data["catalog_blake3"] != pin
                    or data["schema"] != "memory-pager/collection/v1"
                    or json.loads(reply.content[0].text) != data):
                raise RuntimeError(f"invalid {name} response")
            return data["result"]

        answer, state = await asyncio.gather(call("find_evidence", query="Approval"),
                                             call("compare_sources", documents=["vote"]))
        if state["status"] != "current" or answer["guidance"] != "check_record_gap":
            raise RuntimeError("wrong document state or missing qualification")
        ref = answer["snippets"][0]["evidence"]
        result = await call("verify_evidence", evidence=ref)
        if not (result["verified"] and result["current"] and result["text"] == note.read_text(encoding="utf-8")):
            raise RuntimeError("invalid quotation")
        subprocess.check_output([*cmd, "--expected-catalog-blake3", pin, "collection", "delete", "vote"])
        stale = await client.call_tool("find_evidence", {"query": "Approval"})
        if not stale.isError or stale.structuredContent:
            raise RuntimeError("stale session served a result")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(check(Path(sys.argv[1]).resolve(strict=True), Path(tmp)))
    print("MCP stdio check passed")

# SPDX-License-Identifier: GPL-3.0-or-later
"""``presence.schema.json`` applied (standard library only): used by ``test_schema.py`` on what the reader writes and by
``--selfcheck`` of both ``stub-meshmud.py`` on what they write. Not a general JSON Schema validator: a keyword it does
not know raises, so the schema cannot grow a rule that nothing checks.
"""
import json
import os
import re

PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "presence.schema.json")
with open(PATH, encoding="utf-8") as _handle:
    SCHEMA = json.load(_handle)

FILE = SCHEMA
IDENTIFY = SCHEMA["$defs"]["identify"]

_TYPES = {"object": dict, "array": list, "string": str, "integer": int, "number": (int, float)}
_NOTES = {"$schema", "$comment", "$defs", "title", "x-maxDocumentBytes"}  # the last: errors() below


def _is_type(name, value):
    return isinstance(value, _TYPES[name]) and not isinstance(value, bool)  # a bool is an int to Python only


def resolve(schema):
    ref = schema.get("$ref")
    return SCHEMA["$defs"][ref[len("#/$defs/"):]] if ref else schema


def _walk(schema, value, at):
    schema = resolve(schema)
    if "type" in schema and not _is_type(schema["type"], value):
        yield "%s: not %s" % (at, schema["type"])
        return
    for key, rule in schema.items():
        if key == "const":
            if type(value) is not type(rule) or value != rule:
                yield "%s: not %r" % (at, rule)
        elif key == "required":
            yield from ("%s: no %s" % (at, k) for k in rule if k not in value)
        elif key == "properties":
            for k in value:
                if k in rule:
                    yield from _walk(rule[k], value[k], "%s.%s" % (at, k))
                elif schema["additionalProperties"] is False:
                    yield "%s: unknown key %r" % (at, k)
        elif key == "items":
            for i, item in enumerate(value):
                yield from _walk(rule, item, "%s[%d]" % (at, i))
        elif key == "maxItems":
            if len(value) > rule:
                yield "%s: %d items (max %d)" % (at, len(value), rule)
        elif key in ("minimum", "maximum"):
            if not (value >= rule if key == "minimum" else value <= rule):
                yield "%s: %r (%s %r)" % (at, value, key, rule)
        elif key == "pattern":
            if not re.search(rule[:-1] + r"\Z", value):  # `$` alone also matches before a last newline
                yield "%s: %r is not %s" % (at, value, rule)
        elif key == "x-maxUtf8Bytes":
            if len(value.encode("utf-8", "surrogatepass")) > rule:
                yield "%s: over %d bytes" % (at, rule)
        elif key not in _NOTES and key not in ("type", "additionalProperties"):
            raise ValueError("presence.schema.json: keyword %r is not implemented here" % key)


def errors(raw, schema=FILE):
    """Every rule the document ``raw`` (bytes) breaks; an empty list = it conforms."""
    if len(raw) > schema["x-maxDocumentBytes"]:
        return ["%d bytes (max %d)" % (len(raw), schema["x-maxDocumentBytes"])]
    try:
        doc = json.loads(raw)
    except ValueError as exc:
        return ["not JSON: %s" % exc]
    out = list(_walk(schema, doc, "$"))
    if out:
        return out
    rows = doc["nodes"] if schema is FILE else [doc["my_node_info"]]
    out = ["id %s is not node number %d" % (r["id"], r["num"]) for r in rows if r["id"] != "!%08x" % r["num"]]
    if len({r["num"] for r in rows}) != len(rows):
        out.append("a node number comes twice")
    return out

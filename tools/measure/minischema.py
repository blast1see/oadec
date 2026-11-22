"""A small JSON Schema (draft 2020-12) validator: the subset the measurement
manifest schema uses, standard library only.

A schema that uses a keyword this module does not implement is refused with
`UnsupportedKeyword` instead of being half-checked: a validator that skips what
it does not know would report a pass it never checked.
"""
from __future__ import annotations

import re

ANNOTATIONS = {"$schema", "$id", "$comment", "title", "description", "$defs", "examples", "default"}
SUPPORTED = ANNOTATIONS | {
    "type", "properties", "required", "additionalProperties", "items", "enum", "const",
    "pattern", "minLength", "maxLength", "minimum", "maximum", "minItems", "uniqueItems",
    "$ref", "allOf", "anyOf", "oneOf", "if", "then", "else", "not",
}


class UnsupportedKeyword(Exception):
    pass


_TYPES = {
    "object": lambda v: isinstance(v, dict),
    "array": lambda v: isinstance(v, list),
    "string": lambda v: isinstance(v, str),
    "integer": lambda v: isinstance(v, int) and not isinstance(v, bool),
    "number": lambda v: isinstance(v, (int, float)) and not isinstance(v, bool),
    "boolean": lambda v: isinstance(v, bool),
    "null": lambda v: v is None,
}


def _resolve(root, ref: str) -> dict:
    if not ref.startswith("#/"):
        raise UnsupportedKeyword(f"$ref outside this document: {ref}")
    node = root
    for part in ref[2:].split("/"):
        node = node[part.replace("~1", "/").replace("~0", "~")]
    return node


def validate(instance, schema: dict | bool, root: dict | bool | None = None, path: str = "$") -> list[str]:
    """All violations of `schema` by `instance`, as `json-path: message`."""
    root = schema if root is None else root
    if schema is True:
        return []
    if schema is False:
        return [f"{path}: not allowed"]
    unknown = set(schema) - SUPPORTED
    if unknown:
        raise UnsupportedKeyword(f"{path}: {sorted(unknown)}")
    errs: list[str] = []

    if "$ref" in schema:
        errs += validate(instance, _resolve(root, schema["$ref"]), root, path)
    if "type" in schema:
        types = schema["type"] if isinstance(schema["type"], list) else [schema["type"]]
        if not any(_TYPES[t](instance) for t in types):
            return errs + [f"{path}: expected {'/'.join(types)}, got {type(instance).__name__}"]
    if "const" in schema and instance != schema["const"]:
        errs.append(f"{path}: must be {schema['const']!r}")
    if "enum" in schema and instance not in schema["enum"]:
        errs.append(f"{path}: {instance!r} not one of {schema['enum']}")

    if isinstance(instance, str):
        if "pattern" in schema and not re.search(schema["pattern"], instance):
            errs.append(f"{path}: does not match /{schema['pattern']}/")
        if len(instance) < schema.get("minLength", 0):
            errs.append(f"{path}: shorter than {schema['minLength']}")
        if "maxLength" in schema and len(instance) > schema["maxLength"]:
            errs.append(f"{path}: longer than {schema['maxLength']}")
    if isinstance(instance, (int, float)) and not isinstance(instance, bool):
        if "minimum" in schema and instance < schema["minimum"]:
            errs.append(f"{path}: below {schema['minimum']}")
        if "maximum" in schema and instance > schema["maximum"]:
            errs.append(f"{path}: above {schema['maximum']}")
    if isinstance(instance, list):
        if len(instance) < schema.get("minItems", 0):
            errs.append(f"{path}: fewer than {schema['minItems']} items")
        if schema.get("uniqueItems"):
            seen = [repr(x) for x in instance]
            if len(seen) != len(set(seen)):
                errs.append(f"{path}: items not unique")
        if "items" in schema:
            for i, item in enumerate(instance):
                errs += validate(item, schema["items"], root, f"{path}[{i}]")
    if isinstance(instance, dict):
        for key in schema.get("required", []):
            if key not in instance:
                errs.append(f"{path}: missing required '{key}'")
        props = schema.get("properties", {})
        for key, value in instance.items():
            if key in props:
                errs += validate(value, props[key], root, f"{path}.{key}")
            elif "additionalProperties" in schema:
                errs += validate(value, schema["additionalProperties"], root, f"{path}.{key}")

    for sub in schema.get("allOf", []):
        errs += validate(instance, sub, root, path)
    if "anyOf" in schema and not any(not validate(instance, s, root, path) for s in schema["anyOf"]):
        errs.append(f"{path}: matches none of anyOf")
    if "oneOf" in schema:
        n = sum(1 for s in schema["oneOf"] if not validate(instance, s, root, path))
        if n != 1:
            errs.append(f"{path}: matches {n} of oneOf, expected 1")
    if "not" in schema and not validate(instance, schema["not"], root, path):
        errs.append(f"{path}: matches a schema it must not")
    if "if" in schema:
        if not validate(instance, schema["if"], root, path):
            if "then" in schema:
                errs += validate(instance, schema["then"], root, path)
        elif "else" in schema:
            errs += validate(instance, schema["else"], root, path)
    return errs


def check_schema(schema: dict) -> None:
    """Walk a schema once and raise `UnsupportedKeyword` for anything this
    validator would not check."""
    def walk(node, path):
        if isinstance(node, bool):
            return
        unknown = set(node) - SUPPORTED
        if unknown:
            raise UnsupportedKeyword(f"{path}: {sorted(unknown)}")
        for key in ("items", "additionalProperties", "if", "then", "else", "not"):
            if isinstance(node.get(key), (dict, bool)):
                walk(node[key], f"{path}/{key}")
        for key in ("properties", "$defs"):
            for name, sub in node.get(key, {}).items():
                walk(sub, f"{path}/{key}/{name}")
        for key in ("allOf", "anyOf", "oneOf"):
            for i, sub in enumerate(node.get(key, [])):
                walk(sub, f"{path}/{key}/{i}")
    walk(schema, "#")

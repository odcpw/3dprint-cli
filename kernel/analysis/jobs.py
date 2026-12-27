"""Verify hash-bound analysis inputs without importing the retired conductor."""

import hashlib
import json

from kernel.shared.evidence import Failure, verify


def verify_dependencies(value):
    if isinstance(value, dict):
        if isinstance(value.get('path'), str) and isinstance(value.get('sha256'), str):
            verify(value)
        else:
            for child in value.values():
                verify_dependencies(child)
    elif isinstance(value, list):
        for child in value:
            verify_dependencies(child)


def dependency_key(inputs):
    text = json.dumps(inputs, sort_keys=True, separators=(',', ':'), allow_nan=False)
    return hashlib.sha256(text.encode('utf-8')).hexdigest()


def bind(inputs):
    verify_dependencies(inputs)
    return {'schema': '3dp/dependencies/1', 'key': dependency_key(inputs), 'inputs': inputs}


def stale_reason(binding, expected):
    if not isinstance(binding, dict) or binding.get('schema') != '3dp/dependencies/1':
        return 'Legacy result has no complete dependency binding; rerun the operation.'
    if binding.get('key') != dependency_key(binding.get('inputs')):
        return 'Stored dependency binding is inconsistent.'
    if binding['key'] != dependency_key(expected):
        return 'Operation inputs, policy or implementation changed.'
    try:
        verify_dependencies(binding['inputs'])
    except (Failure, KeyError) as exc:
        return str(exc)
    return None

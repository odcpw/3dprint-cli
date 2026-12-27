# Checked mesh exports

Use `3dp help model export` to inspect the request. The following example
requires a new request path and intentionally permits **reported** attribute
loss for a monochrome 3MF. Keep the original GLB for colour or texture work.

```sh
./3dp model status --document figure | jq -e '
  select(.ok) | {schema:"3dp/model-export-request/1",
    model:(.document | {document_id,revision,revision_sha256}),
    format:"3mf",attribute_loss:"allow_reported"}' > export-request.json
./3dp model export --document figure --request export-request.json
```

Review the reopened geometry, attribute losses, intent, named triangle sets
and feature map. Resolve any required or protected feature without an exact
mapping before handing off the export. STL has no named triangle sets and
requires an explicit `max_stl_position_error_mm`. Keep its sidecar evidence.

Slice only the exact checked artifact. Compare its hash to the slice input and
review `3dp assess slice ATTEMPT_DIR`. A [viewing GLB](LIVE-VIEW.md) cannot
replace the checked artifact.

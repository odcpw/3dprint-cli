# Meshy and fal.ai generation

The existing Meshy workflow remains available: create and choose a candidate in
Meshy, download its GLB, then import it with `3dp import --job <new-job> --mesh
<model.glb> --height-mm <height>`. The imported source stays in the job; inspect
and compare it before making it printable. `3dp scene init` can also open a chosen
GLB as an editable Blender scene. A generated model is neither a dimensioned CAD
part nor a validated print.

`3dp fal` is an optional fal.ai queue client. It can submit Meshy models served
through fal, as well as other fal models whose requests and GLB output are
compatible. The endpoint and its settings are explicit; this client does not assume
that a new model version performs the same as a previous Meshy workflow.

## Setup and privacy

Provide a fal API key in the `FAL_KEY` environment variable, using your normal
secret manager or interactive shell. Do not put it in a request file, command-line
argument, Git history, issue or output directory. The client sends it only to the
fal queue API, never to the model-download host. fal receives the complete request
and any selected image bytes; submitted content is subject to the provider's
[retention policy](https://fal.ai/docs/documentation/model-apis/media-expiration).
Submission can incur charges. Review the model's current pricing, terms and inputs
before running `submit`; do not send a private image unless its owner intends that.
`--no-store` asks fal not to retain request and response payloads in request
history. It does not control generated files, provider logs or all other retention.

All paths in the example are local private project paths. Create their parent
folders first. `request.json` holds model-specific settings, not the key; the
smallest request for the following image endpoint is `{}`. A local image is sent
as a data URI and is not copied into the receipt. Its embedded metadata is sent
too; remove metadata first if it should remain private. PNG, JPEG and WebP inputs
are supported, up to 8 MiB each.

```bash
# Supply FAL_KEY privately in your environment before running these commands.
./3dp fal submit --model meshy/v7.1/image-to-3d \
  --request "$PROJECT/request.json" --image "$PROJECT/front.png" \
  --output "$PROJECT/fal/attempt-001"
./3dp fal status --receipt "$PROJECT/fal/attempt-001/receipt.json"
./3dp fal result --receipt "$PROJECT/fal/attempt-001/receipt.json" \
  --output "$PROJECT/fal/result-001"
./3dp import --job "$PROJECT/artwork-job" \
  --from-generation "$PROJECT/fal/result-001/result.json" --height-mm 80
```

For Meshy's multi-view endpoint, select `meshy/v7.1/multi-image-to-3d`, pass
`--image-field image_urls` and repeat `--image` up to four times for views of the
same object. The request can supply other settings from that endpoint's schema.
Check that the views agree. Review remeshing and detail settings explicitly: when
comparing geometry, an automatic polygon reduction can remove important detail.
Set texture, PBR, rigging and animation only when they serve the intended result,
and establish a cost limit before making paid variants.
For Hunyuan3D image-to-3D, select `fal-ai/hunyuan3d-v3/image-to-3d` and use
`--image-field input_image_url`. For an already-hosted image or text-only endpoint,
provide the endpoint's JSON fields directly in the request and omit `--image`.
The input schema belongs to the selected endpoint; the CLI does not infer it.

Each submit creates a new private directory with a hash-bound intent **before**
contacting the queue, then saves the returned request ID in `receipt.json`.
Neither file stores the request body, image bytes or API key. If the connection
fails after submission, the remote outcome may be unknown and no automatic retry
occurs. Check your fal account for a request before considering a fresh submission.
If you find its request ID, `3dp fal recover --intent <attempt>/intent.json
--request-id <id> --output <new-recovery-dir>` creates a receipt without sending
another request. The association is your assertion; check its status before use.
`status` queries only the recorded request. `result` requires completion, downloads
one `model_glb` (or `model_mesh`) into a new directory, checks its GLB header and
length, and records its SHA-256 and receipt. `--field` can select another top-level
file field. This default path does not save signed provider URLs or the full response.
For vision, depth, segmentation or other non-GLB endpoints, use `fal result
--json-result` to save a bounded provider response to `provider-result.json`.
That file can contain private text and signed URLs, so keep it in the private
project directory. The response is not printed to the terminal; a response that
contains the API key or a credential-like field is refused.

Inputs must be regular files, request JSON is limited to 2 MiB, downloads to
512 MiB and each HTTP operation to 90 seconds. Asset downloads accept HTTPS fal
media hosts or Google Cloud Storage and do not follow redirects. If a provider
changes its output host or format, this fails rather than forwarding the key or
silently accepting an unreviewed download. Keep your own original input and the
receipt: hashes detect changes but do not replace backups.

Import verifies the model, receipt and intent hashes, then copies all three records
into the private job. The intent records hashes of the request and images; keep
the original files separately. For fal, reference and artwork import outputs, use
a directory outside Git worktrees or a directory ignored by Git. Outputs in a
stageable Git location are refused to reduce accidental publication.

Source API documentation: [fal asynchronous queue](https://fal.ai/docs/documentation/model-apis/inference/queue),
[Meshy image-to-3D](https://fal.ai/models/meshy/v7.1/image-to-3d/api) and
[Meshy multi-image-to-3D](https://fal.ai/models/meshy/v7.1/multi-image-to-3d/api).
Check current schemas and prices when you use them.

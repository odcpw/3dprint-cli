# Revising a model

Keep the original import. Use `3dp model status --document DOC` for the head
identity and `3dp model feature --document DOC` to inspect existing features.
Status only describes the document. Check results and prepared candidates live
in separate reports bound to exact revisions.

Use [selection](SELECTION.md) to bind a feature. With the current selection ID
and document binding, fill the declaration returned by `3dp help model feature`.
Set `protect` to true for a region whose geometry must survive preparation.

For a shape change, inspect `model_contract.edit_requests` in `3dp help model`.
Use `3dp model edit --document DOC --request edit.json --propose` to keep the
head unchanged while reviewing the candidate. Use a distinct request ID for
acceptance. Inspect before and after views, protected features and dimensions.
Undo creates a new revision. Recheck the head before using another request.

## Reducing protection

If a proposed feature revision removes protection or replaces protected
membership, the CLI returns `feature_protection_change_pending` without publishing.
Review `protection_review.change` against the original and proposed highlights.
Show the user exactly which detail would lose protection and why. Stop if they
have not agreed. Keep the original protection unless the change is necessary.

After explicit agreement, apply the exact revision request with
`--confirm-protection-change` and the matching `protection_review.sha256`.
The digest binds the decision to the parent, old and new selections, and requested
change. It records acknowledgement. It cannot authenticate who typed it.
Changing the request requires a fresh review. Reselect edited geometry before
protecting it again. This grants no permission for a printer action.

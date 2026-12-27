# Bases and constructive edits

For a figurine, inspect the front and underside before adding geometry.
`3dp model prepare --document DOC --height-mm 80 --base-mm 2 --plan-only`
plans a **new** elliptical base. An existing pedestal remains part of the
sculpture. Check `base_review`, the planned overlap, the resulting height
and the joint. A flat contact area alone does not prove stability.

Edit the [prepare request](PREPARE.md) for a rectangular base, a plinth,
a cut depth or an underside magnet recess. Verify clearance against the
smallest measured wall and the actual part. For an isolated boolean edit
see `model_contract.edit_requests.construct` in `3dp help model` and propose
the operation before accepting it. Keep precision interfaces in Solidcraft.

Check `availability.fmodeller` in `3dp capabilities --compact --available`.
The construct worker is a companion of the local CLI. Run through the launcher
to build it. An invalid scratch override is an error. Unset it to use the
system temporary directory.

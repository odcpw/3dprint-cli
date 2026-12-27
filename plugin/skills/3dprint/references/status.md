# Direct printer status

Use this route for a question about progress, temperatures, readiness or a
printer error. The question authorizes the read-only queries needed to answer;
it does not authorize motion, heating, upload, restart or a new print.

Use the explicitly configured Moonraker endpoint (`MOONRAKER_URL`) and the
existing authenticated client settings. Keep credentials and addresses private.
Read `GET /printer/info`, then `GET /printer/objects/list` if needed and
`GET /printer/objects/query?print_stats&virtual_sdcard&extruder&heater_bed`.
Only query chamber or other sensors found in the object list. Missing values are
unknown. If the endpoint is unset, report missing configuration. Distinguish that
from a timeout, access refusal or a firmware error. Never guess an address.

Give the query time, current state, file and progress when available, plus
actual and target temperatures. A firmware-ready state does not establish that
the printer is idle, cold or clear. A completed job or a camera image does not
establish physical fit, finish or function. A saved project status is evidence
about that project, not a substitute for a live printer query.

If a camera helps answer the question, use its configured URL and a current frame,
and state its timestamp and visibility limits. End with the answer unless the
user requests another action. Any heat, movement, queue, power or restart action
must follow the separate physical-action and machine-command gates in the skill.

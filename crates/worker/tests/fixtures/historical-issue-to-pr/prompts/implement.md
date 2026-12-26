Implement the planned change within the authorized scope.

Preserve existing architecture and safety boundaries, add meaningful tests, and
return a durable changed-file artifact suitable for the test node. Do not push
or open a pull request; those writes occur behind a separate approval gate.

Return only JSON matching the declared change-set schema. Each file entry must
include `path`, `changeType`, and the complete desired UTF-8 `content`. Do not
wrap the JSON in Markdown fences.

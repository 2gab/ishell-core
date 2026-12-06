#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
set -euo pipefail

status=0

while IFS= read -r -d '' file; do
    if ! head -n 5 "$file" | grep -q 'SPDX-License-Identifier: GPL-3.0-or-later'; then
        echo "missing SPDX header in first 5 lines: $file" >&2
        status=1
    fi
done < <(git ls-files -z -- '*.rs' '*.toml' '*.sh' '*.yml')

exit "$status"

#!/bin/bash
# Seed database with test data after migrations have run
set -euo pipefail

echo "Waiting for Pkgly to complete migrations..."

pkgly_ready() {
    exec 3<>/dev/tcp/pkgly/8888 2>/dev/null || return 1
    printf 'GET /health HTTP/1.0\r\nHost: pkgly\r\n\r\n' >&3 || { exec 3>&- 3<&-; return 1; }
    local status_line=""
    IFS= read -r status_line <&3 || true
    exec 3>&- 3<&-
    [[ "$status_line" == *" 200 "* ]]
}

# Pkgly completes SQLx migrations before binding port 8888.
MAX_WAIT=60
ELAPSED=0

while [ $ELAPSED -lt $MAX_WAIT ]; do
    if pkgly_ready; then
        echo "Pkgly migrations complete, seeding database..."
        break
    fi
    sleep 1
    ((ELAPSED+=1))

    if [ $((ELAPSED % 10)) -eq 0 ]; then
        echo "  Still waiting for migrations... (${ELAPSED}s / ${MAX_WAIT}s)"
    fi
done

if [ $ELAPSED -ge $MAX_WAIT ]; then
    echo "ERROR: Migrations did not complete within ${MAX_WAIT} seconds"
    exit 1
fi

# Apply seed data
echo "Applying seed data..."
if PGPASSWORD=pkgly psql -v ON_ERROR_STOP=1 --single-transaction -h postgres -U pkgly -d pkgly_test -f /seed-data.sql; then
    echo "✓ Database seeded successfully"
    echo "📢 Pkgly needs to be restarted to load the seeded repositories"
    echo "   Run: docker compose restart pkgly"
    exit 0
else
    echo "✗ Failed to seed database"
    exit 1
fi

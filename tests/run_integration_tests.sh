#!/bin/bash
# ABOUTME: Orchestrates Docker-backed integration test suites for Pkgly.
# ABOUTME: Starts the shared stack and runs selected repository or web tests.
# Main integration test orchestrator
# Runs all or specific integration tests for Pkgly

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DOCKER_DIR="${SCRIPT_DIR}/docker"
INTEGRATION_DIR="${SCRIPT_DIR}/integration"

if [ -n "${PKGLY_INTEGRATION_COMPOSE_OVERRIDE:-}" ] && [ -f "$PKGLY_INTEGRATION_COMPOSE_OVERRIDE" ]; then
    COMPOSE_CMD=(docker compose -f "${DOCKER_DIR}/docker-compose.test.yml" -f "$PKGLY_INTEGRATION_COMPOSE_OVERRIDE")
else
    COMPOSE_CMD=(docker compose -f "${DOCKER_DIR}/docker-compose.test.yml")
fi
PKGLY_INTERNAL_URL="${PKGLY_URL:-http://pkgly:8888}"

# Colors
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

print_color() {
    local color="$1"
    local message="$2"
    echo -e "${color}${message}${NC}"
}

print_header() {
    echo ""
    print_color "$BLUE" "============================================"
    print_color "$BLUE" " Pkgly Integration Test Suite"
    print_color "$BLUE" "============================================"
    echo ""
}

print_usage() {
    cat <<EOF
Usage: $0 [OPTIONS] [TEST_SUITE...]

Run integration tests for Pkgly package repositories.

OPTIONS:
    -h, --help              Show this help message
    -b, --build             Rebuild Docker images before testing
    -c, --clean             Clean up test environment before starting
    -s, --stop              Stop test environment after completion
    -v, --verbose           Verbose output (set -x)
    -k, --keep-running      Keep test environment running after tests

TEST_SUITES:
    maven       Run Maven integration tests
    npm         Run NPM integration tests
    docker      Run Docker hosted registry integration tests
    s3          Run RustFS-backed S3 storage and Docker repository tests
    docker_proxy Run Docker proxy cache integration tests
    python      Run Python/PyPI integration tests
    python_virtual Run Python virtual repository integration tests
    php         Run PHP/Composer integration tests
    ruby        Run RubyGems integration tests
    go          Run Go integration tests
    debian      Run Debian repository integration tests
    cargo       Run Cargo registry integration tests
    helm        Run Helm integration tests
    nuget       Run NuGet integration tests
    terraform   Run Terraform provider repository integration tests
    ansible     Run Ansible Galaxy role and collection integration tests
    web_refresh Run web route refresh integration tests
    access_logs Run HTTP access log enrichment integration tests
    security    Run security hardening integration tests
    storage_deletion Run storage deletion cascade and package cleanup tests
    mcp         Run MCP stdio and scoped authorization tests (requires host Python 3)
    all         Run all test suites (default)

EXAMPLES:
    # Run all tests
    $0

    # Run specific test suites
    $0 maven npm

    # Rebuild images and run tests
    $0 --build --clean

    # Run tests and keep environment running
    $0 --keep-running maven

ENVIRONMENT VARIABLES:
    PKGLY_URL       Pkgly server URL (default: http://pkgly:8888)
    TEST_TOKEN      Authentication token (default: NPDxeLFM8ehXKteIHW7DFy1chf2QaYdf)

EOF
}

# Parse arguments
BUILD=0
CLEAN=0
STOP=1
VERBOSE=0
KEEP_RUNNING=0
TEST_SUITES=()

while [[ $# -gt 0 ]]; do
    case $1 in
        -h|--help)
            print_usage
            exit 0
            ;;
        -b|--build)
            BUILD=1
            shift
            ;;
        -c|--clean)
            CLEAN=1
            shift
            ;;
        -s|--stop)
            STOP=1
            shift
            ;;
        -v|--verbose)
            VERBOSE=1
            shift
            ;;
        -k|--keep-running)
            KEEP_RUNNING=1
            STOP=0
            shift
            ;;
        maven|npm|docker|s3|docker_proxy|python|python_virtual|php|ruby|go|debian|cargo|helm|nuget|terraform|ansible|web_refresh|access_logs|security|storage_deletion|mcp)
            TEST_SUITES+=("$1")
            shift
            ;;
        all)
            TEST_SUITES=(maven npm docker s3 docker_proxy python python_virtual php ruby go debian cargo helm nuget terraform ansible web_refresh access_logs security storage_deletion mcp)
            shift
            ;;
        *)
            print_color "$RED" "Unknown option: $1"
            print_usage
            exit 1
            ;;
    esac
done

# Default to all tests if none specified
if [ ${#TEST_SUITES[@]} -eq 0 ]; then
    TEST_SUITES=(maven npm docker s3 docker_proxy python python_virtual php ruby go debian cargo helm nuget terraform ansible web_refresh access_logs security storage_deletion mcp)
fi

# Enable verbose mode
if [ $VERBOSE -eq 1 ]; then
    set -x
fi

print_header

# Clean up if requested
if [ $CLEAN -eq 1 ]; then
    print_color "$YELLOW" "Cleaning up test environment..."
    "${COMPOSE_CMD[@]}" down -v > /dev/null 2>&1 || true
    print_color "$GREEN" "✓ Cleanup complete"
    echo ""
fi

# Build images if requested
if [ $BUILD -eq 1 ]; then
    print_color "$YELLOW" "Building Docker images..."
    "${COMPOSE_CMD[@]}" build
    print_color "$GREEN" "✓ Build complete"
    echo ""
fi

REQUIRED_SERVICES=(postgres pkgly test-runner docker mailpit rustfs)
RUNNING_SERVICES=$("${COMPOSE_CMD[@]}" ps --status running --services 2>/dev/null || true)
ALL_REQUIRED_RUNNING=1
for svc in "${REQUIRED_SERVICES[@]}"; do
    if ! grep -qx "$svc" <<<"$RUNNING_SERVICES"; then
        ALL_REQUIRED_RUNNING=0
        break
    fi
done

REUSE_ENV=0
if [ $ALL_REQUIRED_RUNNING -eq 1 ] && [ $CLEAN -eq 0 ] && [ $BUILD -eq 0 ]; then
    REUSE_ENV=1
fi

NEEDS_ACCESS_LOG_VOLUME=0
for suite in "${TEST_SUITES[@]}"; do
    if [ "$suite" = "access_logs" ]; then
        NEEDS_ACCESS_LOG_VOLUME=1
        break
    fi
done

if [ $REUSE_ENV -eq 1 ] && [ $NEEDS_ACCESS_LOG_VOLUME -eq 1 ]; then
    if ! "${COMPOSE_CMD[@]}" exec -T test-runner \
       test -d /pkgly-storage 2>/dev/null; then
        REUSE_ENV=0
    fi
fi

if [ $REUSE_ENV -eq 1 ]; then
    print_color "$YELLOW" "Test environment already running; reusing existing containers"
    echo ""
else
    # Start test environment
    print_color "$YELLOW" "Starting test environment..."
    "${COMPOSE_CMD[@]}" up -d

    # Wait for services to be healthy
    print_color "$YELLOW" "Waiting for services to be ready..."
    MAX_WAIT=120
    ELAPSED=0

    while [ $ELAPSED -lt $MAX_WAIT ]; do
        COMPOSE_STATUS=$("${COMPOSE_CMD[@]}" ps 2>/dev/null || true)
        if grep -q "healthy" <<<"$COMPOSE_STATUS"; then
            POSTGRES_STATUS=$("${COMPOSE_CMD[@]}" ps postgres 2>/dev/null || true)
            if grep -q "healthy" <<<"$POSTGRES_STATUS"; then
                print_color "$GREEN" "✓ All services are healthy"
                break
            fi
        fi

        sleep 2
        ((ELAPSED+=2))

        if [ $((ELAPSED % 10)) -eq 0 ]; then
            echo "  Still waiting... (${ELAPSED}s / ${MAX_WAIT}s)"
        fi
    done

    if [ $ELAPSED -ge $MAX_WAIT ]; then
        print_color "$RED" "✗ Services did not become healthy within ${MAX_WAIT} seconds"
        "${COMPOSE_CMD[@]}" logs
        "${COMPOSE_CMD[@]}" down
        exit 1
    fi

    # Restart pkgly to load seeded repositories
    print_color "$YELLOW" "Restarting Pkgly to load seeded repositories..."
    "${COMPOSE_CMD[@]}" restart pkgly
    sleep 2  # Give it time to restart
    print_color "$GREEN" "✓ Pkgly restarted"

    echo ""
fi

# Run test suites
TOTAL_SUITES=${#TEST_SUITES[@]}
PASSED_SUITES=0
FAILED_SUITES=0
declare -a FAILED_SUITE_NAMES

for suite in "${TEST_SUITES[@]}"; do
    TEST_SCRIPT="${INTEGRATION_DIR}/test_${suite}.sh"

    if [ ! -f "$TEST_SCRIPT" ]; then
        print_color "$RED" "✗ Test script not found: $TEST_SCRIPT"
        ((FAILED_SUITES+=1))
        FAILED_SUITE_NAMES+=("$suite")
        continue
    fi

    print_color "$BLUE" "Running ${suite} integration tests..."
    echo ""

    # Make script executable
    chmod +x "$TEST_SCRIPT"

    # MCP runs on the host so its client can control the service's stdio subprocess.
    suite_passed=0
    if [ "$suite" = "mcp" ]; then
        if bash "$TEST_SCRIPT" "${COMPOSE_CMD[@]}"; then
            suite_passed=1
        fi
    elif [ "$suite" = "terraform" ]; then
        tls_compose=("${COMPOSE_CMD[@]}" -f "$DOCKER_DIR/docker-compose.terraform.yml")
        terraform_test=("${COMPOSE_CMD[@]}" exec -T test-runner bash /tests/test_terraform.sh)
        if "${terraform_test[@]}" --prepare &&
           "${tls_compose[@]}" up -d --no-deps pkgly &&
           "${terraform_test[@]}" &&
           "${tls_compose[@]}" -f "$DOCKER_DIR/docker-compose.terraform-offline.yml" up -d --no-deps pkgly &&
           "${terraform_test[@]}" --offline; then
            suite_passed=1
        fi
        # Always restore HTTP for subsequent suites, including after a failed CLI install.
        if ! "${COMPOSE_CMD[@]}" up -d --no-deps pkgly ||
           ! "${COMPOSE_CMD[@]}" exec -T test-runner curl --retry 8 --retry-connrefused --retry-delay 1 -fs "$PKGLY_INTERNAL_URL/health" >/dev/null; then
            suite_passed=0
        fi
    elif "${COMPOSE_CMD[@]}" exec -T test-runner bash "/tests/test_${suite}.sh"; then
        suite_passed=1
    fi

    # Restart Pkgly between the two S3 phases so the second phase verifies that the persisted
    # RustFS-backed cache and repository configuration survive a process restart.
    if [ "$suite" = "s3" ] && [ "$suite_passed" -eq 1 ]; then
        print_color "$YELLOW" "Restarting Pkgly for S3 cache-recovery checks..."
        if ! "${COMPOSE_CMD[@]}" restart pkgly; then
            suite_passed=0
        else
            restarted=0
            for _ in {1..60}; do
                if "${COMPOSE_CMD[@]}" exec -T test-runner curl -fsS "${PKGLY_INTERNAL_URL}/" >/dev/null 2>&1; then
                    restarted=1
                    break
                fi
                sleep 1
            done
            if [ "$restarted" -ne 1 ]; then
                suite_passed=0
            elif ! "${COMPOSE_CMD[@]}" stop rustfs; then
                suite_passed=0
            else
                if ! "${COMPOSE_CMD[@]}" exec -T -e PKGLY_S3_PHASE=post_restart test-runner \
                    bash "/tests/test_${suite}.sh"; then
                    suite_passed=0
                fi

                if ! "${COMPOSE_CMD[@]}" start rustfs; then
                    suite_passed=0
                else
                    rustfs_ready=0
                    for _ in {1..60}; do
                        RUSTFS_STATUS=$("${COMPOSE_CMD[@]}" ps rustfs 2>/dev/null || true)
                        if grep -q "healthy" <<<"$RUSTFS_STATUS"; then
                            rustfs_ready=1
                            break
                        fi
                        sleep 1
                    done
                    if [ "$rustfs_ready" -ne 1 ]; then
                        suite_passed=0
                    fi
                fi

                if [ "$suite_passed" -eq 1 ] && ! "${COMPOSE_CMD[@]}" exec -T -e PKGLY_S3_PHASE=cleanup test-runner \
                    bash "/tests/test_${suite}.sh"; then
                    suite_passed=0
                fi
            fi
        fi
    fi

    if { [ "$suite" = "s3" ] || [ "$suite" = "storage_deletion" ]; } && [ "$suite_passed" -eq 1 ]; then
        print_color "$YELLOW" "Checking that S3-backed repositories left no RustFS objects..."
        if ! "${COMPOSE_CMD[@]}" run --rm --no-deps --entrypoint /bin/sh rustfs-init -c \
            'aws --endpoint-url http://rustfs:9000 s3 ls --recursive s3://pkgly-test >/tmp/objects && test ! -s /tmp/objects'; then
            suite_passed=0
        fi
    fi

    if [ "$suite_passed" -eq 1 ]; then
        print_color "$GREEN" "✓ ${suite} tests PASSED"
        ((PASSED_SUITES+=1))
    else
        print_color "$RED" "✗ ${suite} tests FAILED"
        ((FAILED_SUITES+=1))
        FAILED_SUITE_NAMES+=("$suite")
    fi

    echo ""
done

# Print final summary
echo ""
print_color "$BLUE" "============================================"
print_color "$BLUE" " Final Test Summary"
print_color "$BLUE" "============================================"
echo "  Total test suites:  $TOTAL_SUITES"
print_color "$GREEN" "  Suites passed:      $PASSED_SUITES"

if [ $FAILED_SUITES -gt 0 ]; then
    print_color "$RED" "  Suites failed:      $FAILED_SUITES"
    echo "  Failed suites:      ${FAILED_SUITE_NAMES[*]}"
else
    echo "  Suites failed:      $FAILED_SUITES"
fi

echo ""

# Stop environment if requested
if [ $STOP -eq 1 ] && [ $KEEP_RUNNING -eq 0 ]; then
    print_color "$YELLOW" "Stopping test environment..."
    "${COMPOSE_CMD[@]}" down
    print_color "$GREEN" "✓ Environment stopped"
else
    print_color "$YELLOW" "Test environment is still running"
    echo "  To view logs:  ${COMPOSE_CMD[*]} logs -f"
    echo "  To stop:       ${COMPOSE_CMD[*]} down"
fi

echo ""

# Exit with appropriate code
if [ $FAILED_SUITES -eq 0 ]; then
    print_color "$GREEN" "✓ ALL INTEGRATION TESTS PASSED"
    exit 0
else
    print_color "$RED" "✗ SOME INTEGRATION TESTS FAILED"
    exit 1
fi

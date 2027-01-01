#!/bin/bash
# ABOUTME: Orchestrates Docker-backed integration test suites for Pkgly.
# ABOUTME: Runs independent suites in parallel, serial suites last, and summarizes failures.
# Main integration test orchestrator
# Runs all or specific integration tests for Pkgly

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DOCKER_DIR="${SCRIPT_DIR}/docker"
INTEGRATION_DIR="${SCRIPT_DIR}/integration"
REPORT_SCRIPT="${SCRIPT_DIR}/../scripts/ci/integration-report.py"

if [ -n "${PKGLY_INTEGRATION_COMPOSE_OVERRIDE:-}" ] && [ -f "$PKGLY_INTEGRATION_COMPOSE_OVERRIDE" ]; then
    COMPOSE_CMD=(docker compose -f "${DOCKER_DIR}/docker-compose.test.yml" -f "$PKGLY_INTEGRATION_COMPOSE_OVERRIDE")
else
    COMPOSE_CMD=(docker compose -f "${DOCKER_DIR}/docker-compose.test.yml")
fi
PKGLY_INTERNAL_URL="${PKGLY_URL:-http://pkgly:8888}"

# Slowest parallel-safe suites are queued first to minimize tail latency.
PARALLEL_ORDER=(ansible python_virtual npm maven nuget docker_proxy ruby php python go cargo helm docker debian mcp security web_refresh access_logs)
SERIAL_ORDER=(s3 storage_deletion terraform)
ALL_SUITES=(maven npm docker s3 docker_proxy python python_virtual php ruby go debian cargo helm nuget terraform ansible web_refresh access_logs security storage_deletion mcp)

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
    -j, --jobs N            Max concurrent suites in the parallel phase (default: 4)
        --results-dir DIR   Directory for per-suite logs and pkgly.log
        --list-plan         Print parallel/serial execution plan and exit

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
    # Run all tests (parallel phase with 4 workers, then serial suites)
    $0

    # Run specific test suites sequentially with live output
    $0 -j 1 maven npm

    # Rebuild images and run tests
    $0 --build --clean

    # Run tests and keep environment running
    $0 --keep-running maven

ENVIRONMENT VARIABLES:
    PKGLY_URL                     Pkgly server URL (default: http://pkgly:8888)
    TEST_TOKEN                    Authentication token (default: NPDxeLFM8ehXKteIHW7DFy1chf2QaYdf)
    PKGLY_TEST_JOBS               Default worker count for --jobs (default: 4)
    PKGLY_INTEGRATION_RESULTS_DIR Default directory for --results-dir

EOF
}

contains_suite() {
    local target="$1"
    shift
    local item
    for item in "$@"; do
        if [ "$item" = "$target" ]; then
            return 0
        fi
    done
    return 1
}

build_execution_plan() {
    local suite
    PARALLEL_SUITES=()
    SERIAL_SUITES=()

    for suite in "${PARALLEL_ORDER[@]}"; do
        if contains_suite "$suite" "${TEST_SUITES[@]}"; then
            PARALLEL_SUITES+=("$suite")
        fi
    done
    for suite in "${SERIAL_ORDER[@]}"; do
        if contains_suite "$suite" "${TEST_SUITES[@]}"; then
            SERIAL_SUITES+=("$suite")
        fi
    done
}

# Parse arguments
BUILD=0
CLEAN=0
STOP=1
VERBOSE=0
KEEP_RUNNING=0
LIST_PLAN=0
JOBS="${PKGLY_TEST_JOBS:-4}"
RESULTS_DIR="${PKGLY_INTEGRATION_RESULTS_DIR:-}"
USER_RESULTS_DIR=0
if [ -n "$RESULTS_DIR" ]; then
    USER_RESULTS_DIR=1
fi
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
        -j|--jobs)
            if [ $# -lt 2 ]; then
                print_color "$RED" "Option $1 requires a positive integer argument"
                exit 1
            fi
            JOBS="$2"
            shift 2
            ;;
        --results-dir)
            if [ $# -lt 2 ]; then
                print_color "$RED" "Option $1 requires a directory path"
                exit 1
            fi
            RESULTS_DIR="$2"
            USER_RESULTS_DIR=1
            shift 2
            ;;
        --list-plan)
            LIST_PLAN=1
            shift
            ;;
        maven|npm|docker|s3|docker_proxy|python|python_virtual|php|ruby|go|debian|cargo|helm|nuget|terraform|ansible|web_refresh|access_logs|security|storage_deletion|mcp)
            TEST_SUITES+=("$1")
            shift
            ;;
        all)
            TEST_SUITES=("${ALL_SUITES[@]}")
            shift
            ;;
        *)
            print_color "$RED" "Unknown option: $1"
            print_usage
            exit 1
            ;;
    esac
done

if ! [[ "$JOBS" =~ ^[1-9][0-9]{0,2}$ ]] || [ "$JOBS" -gt 64 ]; then
    print_color "$RED" "Invalid --jobs value: '$JOBS' (expected an integer between 1 and 64)"
    exit 1
fi

# Default to all tests if none specified
if [ ${#TEST_SUITES[@]} -eq 0 ]; then
    TEST_SUITES=("${ALL_SUITES[@]}")
fi

build_execution_plan

if [ $LIST_PLAN -eq 1 ]; then
    echo "jobs=${JOBS}"
    echo "parallel=${PARALLEL_SUITES[*]+"${PARALLEL_SUITES[*]}"}"
    echo "serial=${SERIAL_SUITES[*]+"${SERIAL_SUITES[*]}"}"
    exit 0
fi

# Enable verbose mode
if [ $VERBOSE -eq 1 ]; then
    set -x
fi

# Initialize an isolated per-run results directory before starting Compose so startup failures keep logs.
if [ $USER_RESULTS_DIR -eq 1 ]; then
    mkdir -p "$RESULTS_DIR"
    RUN_RESULTS_DIR="$(mktemp -d "${RESULTS_DIR}/run-XXXXXX")"
else
    RUN_RESULTS_DIR="$(mktemp -d "${TMPDIR:-/tmp}/pkgly-integration-XXXXXX")"
fi
RECORDS_FILE="${RUN_RESULTS_DIR}/records.tsv"
: > "$RECORDS_FILE"

stop_environment_if_requested() {
    if [ $STOP -eq 1 ] && [ $KEEP_RUNNING -eq 0 ]; then
        print_color "$YELLOW" "Stopping test environment..."
        "${COMPOSE_CMD[@]}" down || true
        print_color "$GREEN" "✓ Environment stopped"
    else
        print_color "$YELLOW" "Test environment is still running"
        echo "  To view logs:  ${COMPOSE_CMD[*]} logs -f"
        echo "  To stop:       ${COMPOSE_CMD[*]} down"
    fi
}

append_pkgly_phase_logs() {
    local label="$1"
    local dest="$2"
    {
        printf '\n=== %s ===\n' "$label"
        "${COMPOSE_CMD[@]}" logs --no-color pkgly 2>&1 || true
    } >> "$dest"
}

capture_startup_failure_logs() {
    "${COMPOSE_CMD[@]}" logs --no-color > "${RUN_RESULTS_DIR}/compose-startup.log" 2>&1 || true
    "${COMPOSE_CMD[@]}" logs --no-color pkgly > "${RUN_RESULTS_DIR}/pkgly.log" 2>&1 || true
    print_color "$YELLOW" "Startup logs preserved in: ${RUN_RESULTS_DIR}"
}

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
    # docker compose up -d waits for all depends_on healthchecks and db-seeder completion.
    print_color "$YELLOW" "Starting test environment..."
    if ! "${COMPOSE_CMD[@]}" up -d; then
        print_color "$RED" "✗ Failed to start test environment"
        capture_startup_failure_logs
        stop_environment_if_requested
        exit 1
    fi
    print_color "$GREEN" "✓ All services are healthy"

    # Restart pkgly to load seeded repositories
    print_color "$YELLOW" "Restarting Pkgly to load seeded repositories..."
    if ! "${COMPOSE_CMD[@]}" restart pkgly; then
        print_color "$RED" "✗ Failed to restart Pkgly"
        capture_startup_failure_logs
        stop_environment_if_requested
        exit 1
    fi
    restarted=0
    for _ in {1..60}; do
        if "${COMPOSE_CMD[@]}" exec -T test-runner curl -fsS "${PKGLY_INTERNAL_URL}/health" >/dev/null 2>&1; then
            restarted=1
            break
        fi
        sleep 1
    done
    if [ "$restarted" -ne 1 ]; then
        print_color "$RED" "✗ Pkgly did not become healthy within 60 seconds after restart"
        capture_startup_failure_logs
        stop_environment_if_requested
        exit 1
    fi
    print_color "$GREEN" "✓ Pkgly restarted"

    echo ""
fi

run_single_suite() {
    local suite="$1"
    local test_script="${INTEGRATION_DIR}/test_${suite}.sh"

    if [ ! -f "$test_script" ]; then
        echo "Test script not found: $test_script"
        return 1
    fi

    chmod +x "$test_script"

    # MCP runs on the host so its client can control the service's stdio subprocess.
    local suite_passed=0
    if [ "$suite" = "mcp" ]; then
        if bash "$test_script" "${COMPOSE_CMD[@]}"; then
            suite_passed=1
        fi
    elif [ "$suite" = "terraform" ]; then
        local tls_compose=("${COMPOSE_CMD[@]}" -f "$DOCKER_DIR/docker-compose.terraform.yml")
        local terraform_test=("${COMPOSE_CMD[@]}" exec -T test-runner bash /tests/test_terraform.sh)
        local tf_log="${RUN_RESULTS_DIR}/pkgly-terraform.log"
        local pre_tf_log="${RUN_RESULTS_DIR}/pkgly-pre-terraform.log"
        if "${terraform_test[@]}" --prepare; then
            append_pkgly_phase_logs "pre-terraform" "$pre_tf_log"
            if "${tls_compose[@]}" up -d --no-deps pkgly; then
                if "${terraform_test[@]}"; then
                    append_pkgly_phase_logs "terraform tls" "$tf_log"
                    if "${tls_compose[@]}" -f "$DOCKER_DIR/docker-compose.terraform-offline.yml" up -d --no-deps pkgly; then
                        if "${terraform_test[@]}" --offline; then
                            suite_passed=1
                        fi
                        append_pkgly_phase_logs "terraform offline" "$tf_log"
                    fi
                else
                    append_pkgly_phase_logs "terraform tls" "$tf_log"
                fi
            fi
        fi
        # Always restore HTTP for subsequent suites, including after a failed CLI install.
        if ! "${COMPOSE_CMD[@]}" up -d --no-deps pkgly ||
           ! "${COMPOSE_CMD[@]}" exec -T test-runner curl --retry 8 --retry-connrefused --retry-delay 1 -fs "$PKGLY_INTERNAL_URL/health" >/dev/null; then
            suite_passed=0
        fi
    elif "${COMPOSE_CMD[@]}" exec -T \
        -e "DOCKER_CONFIG=/tmp/pkgly-docker-config-${suite}" \
        test-runner bash -c 'mkdir -p "$DOCKER_CONFIG" && exec bash "$1"' _ "/tests/test_${suite}.sh"; then
        suite_passed=1
    fi

    # Restart Pkgly between the two S3 phases so the second phase verifies that the persisted
    # RustFS-backed cache and repository configuration survive a process restart.
    if [ "$suite" = "s3" ] && [ "$suite_passed" -eq 1 ]; then
        print_color "$YELLOW" "Restarting Pkgly for S3 cache-recovery checks..."
        if ! "${COMPOSE_CMD[@]}" restart pkgly; then
            suite_passed=0
        else
            local restarted=0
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
                if ! "${COMPOSE_CMD[@]}" exec -T -e "DOCKER_CONFIG=/tmp/pkgly-docker-config-${suite}" -e PKGLY_S3_PHASE=post_restart test-runner \
                    bash "/tests/test_${suite}.sh"; then
                    suite_passed=0
                fi

                if ! "${COMPOSE_CMD[@]}" start rustfs; then
                    suite_passed=0
                else
                    local rustfs_ready=0
                    for _ in {1..60}; do
                        local rustfs_status
                        rustfs_status=$("${COMPOSE_CMD[@]}" ps rustfs 2>/dev/null || true)
                        if grep -q "healthy" <<<"$rustfs_status"; then
                            rustfs_ready=1
                            break
                        fi
                        sleep 1
                    done
                    if [ "$rustfs_ready" -ne 1 ]; then
                        suite_passed=0
                    fi
                fi

                if [ "$suite_passed" -eq 1 ] && ! "${COMPOSE_CMD[@]}" exec -T -e "DOCKER_CONFIG=/tmp/pkgly-docker-config-${suite}" -e PKGLY_S3_PHASE=cleanup test-runner \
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
        return 0
    fi
    return 1
}

record_result() {
    local suite="$1"
    local phase="$2"
    local status="$3"
    local duration="$4"
    printf '%s\t%s\t%s\t%s\n' "$suite" "$phase" "$status" "$duration" >> "$RECORDS_FILE"
    if [ "$status" = "PASS" ]; then
        PASSED_SUITES=$((PASSED_SUITES + 1))
    else
        FAILED_SUITES=$((FAILED_SUITES + 1))
    fi
}

run_suite_streaming() {
    local suite="$1"
    local phase="$2"
    local log_file="${RUN_RESULTS_DIR}/${suite}.log"
    local start_ts
    local duration
    local rc

    print_color "$BLUE" "Running ${suite} integration tests..."
    echo ""
    start_ts=$(date +%s)
    set +e
    run_single_suite "$suite" 2>&1 | tee "$log_file"
    rc=${PIPESTATUS[0]}
    set -e
    duration=$(( $(date +%s) - start_ts ))

    if [ "$rc" -eq 0 ]; then
        record_result "$suite" "$phase" "PASS" "$duration"
        print_color "$GREEN" "✓ ${suite} tests PASSED (${duration}s)"
    else
        record_result "$suite" "$phase" "FAIL" "$duration"
        print_color "$RED" "✗ ${suite} tests FAILED (${duration}s)"
    fi
    echo ""
}

run_suite_captured() {
    local suite="$1"
    local phase="$2"
    local log_file="${RUN_RESULTS_DIR}/${suite}.log"
    local start_ts
    local duration
    local status="FAIL"

    start_ts=$(date +%s)
    if run_single_suite "$suite" >"$log_file" 2>&1; then
        status="PASS"
    fi
    duration=$(( $(date +%s) - start_ts ))

    record_result "$suite" "$phase" "$status" "$duration"
    if [ "$status" = "PASS" ]; then
        print_color "$GREEN" "[PASS] ${suite} (${duration}s)"
    else
        print_color "$RED" "[FAIL] ${suite} (${duration}s)"
    fi
}

run_parallel_phase() {
    if [ "${#PARALLEL_SUITES[@]}" -eq 0 ]; then
        return 0
    fi

    if [ "$STREAM_MODE" -eq 1 ]; then
        local suite
        for suite in "${PARALLEL_SUITES[@]}"; do
            run_suite_streaming "$suite" "parallel"
        done
        return 0
    fi

    print_color "$BLUE" "Running ${#PARALLEL_SUITES[@]} parallel-safe suites (jobs=${JOBS})..."
    local active_pids=()
    local active_suites=()
    local next_idx=0
    local num_parallel="${#PARALLEL_SUITES[@]}"

    while [ "$next_idx" -lt "$num_parallel" ] || [ "${#active_pids[@]}" -gt 0 ]; do
        while [ "${#active_pids[@]}" -lt "$JOBS" ] && [ "$next_idx" -lt "$num_parallel" ]; do
            local suite="${PARALLEL_SUITES[$next_idx]}"
            local log_file="${RUN_RESULTS_DIR}/${suite}.log"
            local meta_file="${RUN_RESULTS_DIR}/${suite}.meta"
            next_idx=$((next_idx + 1))

            (
                start_ts=$(date +%s)
                if run_single_suite "$suite" >"$log_file" 2>&1; then
                    status="PASS"
                else
                    status="FAIL"
                fi
                duration=$(( $(date +%s) - start_ts ))
                printf '%s\t%s\n' "$status" "$duration" >"$meta_file"
            ) &
            active_pids+=("$!")
            active_suites+=("$suite")
        done

        local reaped=0
        local new_pids=()
        local new_suites=()
        local i=0
        while [ "$i" -lt "${#active_pids[@]}" ]; do
            local pid="${active_pids[$i]}"
            local suite="${active_suites[$i]}"
            if kill -0 "$pid" 2>/dev/null; then
                new_pids+=("$pid")
                new_suites+=("$suite")
            else
                wait "$pid" || true
                local meta_file="${RUN_RESULTS_DIR}/${suite}.meta"
                local status="FAIL"
                local duration=0
                if [ -f "$meta_file" ]; then
                    IFS=$'\t' read -r status duration <"$meta_file" || true
                fi
                record_result "$suite" "parallel" "$status" "$duration"
                if [ "$status" = "PASS" ]; then
                    print_color "$GREEN" "[PASS] ${suite} (${duration}s)"
                else
                    print_color "$RED" "[FAIL] ${suite} (${duration}s)"
                fi
                reaped=1
            fi
            i=$((i + 1))
        done
        active_pids=(${new_pids[@]+"${new_pids[@]}"})
        active_suites=(${new_suites[@]+"${new_suites[@]}"})
        if [ "$reaped" -eq 0 ] && [ "${#active_pids[@]}" -gt 0 ]; then
            sleep 0.2
        fi
    done
    echo ""
}

run_serial_phase() {
    if [ "${#SERIAL_SUITES[@]}" -eq 0 ]; then
        return 0
    fi

    if [ "$STREAM_MODE" -eq 0 ]; then
        print_color "$BLUE" "Running ${#SERIAL_SUITES[@]} serial suites..."
    fi
    local suite
    for suite in "${SERIAL_SUITES[@]}"; do
        if [ "$STREAM_MODE" -eq 1 ]; then
            run_suite_streaming "$suite" "serial"
        else
            run_suite_captured "$suite" "serial"
        fi
    done
    if [ "$STREAM_MODE" -eq 0 ]; then
        echo ""
    fi
}

TOTAL_SUITES=$(( ${#PARALLEL_SUITES[@]} + ${#SERIAL_SUITES[@]} ))
PASSED_SUITES=0
FAILED_SUITES=0
STREAM_MODE=0
if [ "$JOBS" -eq 1 ] || [ "$TOTAL_SUITES" -eq 1 ]; then
    STREAM_MODE=1
fi

RUN_START_TS=$(date +%s)
run_parallel_phase
run_serial_phase
WALL_SECONDS=$(( $(date +%s) - RUN_START_TS ))

# Capture server logs before stopping containers when any suite fails.
if [ "$FAILED_SUITES" -gt 0 ]; then
    : > "${RUN_RESULTS_DIR}/pkgly.log"
    if [ -s "${RUN_RESULTS_DIR}/pkgly-pre-terraform.log" ]; then
        cat "${RUN_RESULTS_DIR}/pkgly-pre-terraform.log" >> "${RUN_RESULTS_DIR}/pkgly.log"
    fi
    if [ -s "${RUN_RESULTS_DIR}/pkgly-terraform.log" ]; then
        cat "${RUN_RESULTS_DIR}/pkgly-terraform.log" >> "${RUN_RESULTS_DIR}/pkgly.log"
    fi
    append_pkgly_phase_logs "post-terraform" "${RUN_RESULTS_DIR}/pkgly.log"
fi
rm -f "${RUN_RESULTS_DIR}/pkgly-pre-terraform.log" "${RUN_RESULTS_DIR}/pkgly-terraform.log"

REPORT_ARGS=(
    --results-dir "$RUN_RESULTS_DIR"
    --records "$RECORDS_FILE"
    --wall-seconds "$WALL_SECONDS"
)
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    REPORT_ARGS+=(--github-summary "$GITHUB_STEP_SUMMARY")
fi
if [ "${GITHUB_ACTIONS:-}" = "true" ]; then
    REPORT_ARGS+=(--github-actions)
fi
if ! command -v python3 >/dev/null 2>&1 || ! python3 "$REPORT_SCRIPT" "${REPORT_ARGS[@]}"; then
    print_color "$YELLOW" "Warning: failed to run integration report script; printing fallback summary"
    echo "  Total: ${TOTAL_SUITES}  Passed: ${PASSED_SUITES}  Failed: ${FAILED_SUITES}  Wall time: ${WALL_SECONDS}s"
fi

echo ""

stop_environment_if_requested

echo ""

if [ $USER_RESULTS_DIR -eq 0 ]; then
    if [ "$FAILED_SUITES" -eq 0 ]; then
        rm -rf "$RUN_RESULTS_DIR"
    else
        print_color "$YELLOW" "Failure logs preserved in: ${RUN_RESULTS_DIR}"
    fi
fi

# Exit with appropriate code
if [ $FAILED_SUITES -eq 0 ]; then
    print_color "$GREEN" "✓ ALL INTEGRATION TESTS PASSED"
    exit 0
else
    print_color "$RED" "✗ SOME INTEGRATION TESTS FAILED"
    exit 1
fi

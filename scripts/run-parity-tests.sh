#!/usr/bin/env bash
# Run the whole suite in the JDK environments it needs and report the tests that fail
# everywhere they were expected to pass (a test passes when it passes in the environment it
# was written for).
#
#  * env "jdk25":    the bridge and the tests run on a JDK 25 WITHOUT lib/src.zip (Debian's
#                    openjdk-25-jdk). Expected outputs such as variable names derived from JDK
#                    parameter names depend on the bridge JVM and on JDK sources being absent.
#  * env "jdk21":    Gradle 8.5 cannot run on JDK 25, so the Gradle-backed tests need JAVA_HOME at a
#                    JDK 21. Fewer test threads keep parallel Gradle imports from starving each other.
#  * env "jdk25src": a JDK 25 WITH lib/src.zip, for runtime-source attachments and the
#                    extra language-feature recording made with attached JDK sources.
#
# Prerequisites (see docs/PARITY_STATUS.md, "Test environment"):
#   JDK25_NOSRC (default /usr/lib/jvm/java-25-openjdk-amd64), $JDKS/jdk21, $JDKS/jdk25 (Temurin 25)
#   ~/.gradle/wrapper/dists/gradle-8.5-bin/<any>/gradle-8.5   (the importer reads it, it does not download)
#   ~/.gradle/gradle.properties with org.gradle.java.installations.paths for the toolchain tests
#   ~/.m2 populated: `mvn dependency:get` for commons-primitives:1.0:jar:javadoc and
#   com.aspose:aspose-words:15.12.0 (jdk16, javadoc)
set -u
JDKS="${JDKS:-$HOME/.local/jdks}"
JDK25_NOSRC="${JDK25_NOSRC:-/usr/lib/jvm/java-25-openjdk-amd64}"
OUT="${OUT:-${TMPDIR:-/tmp}/parity-tests}"
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"
cd "$(dirname "$0")/.."
python3 scripts/parity-results.py snapshot "$OUT" || exit 1
cleanup() {
  python3 scripts/parity-results.py restore "$OUT"
  for name in jdk25 jdk21 jdk25src; do
    if [[ -f "$OUT/$name.tmpdir" ]]; then
      python3 scripts/parity-results.py stop-bridge "$(cat "$OUT/$name.tmpdir")"
    fi
  done
}
trap cleanup EXIT

# run_env NAME JAVA_HOME THREADS [cargo test args...]
run_env() {
  local name="$1" java_home="$2" threads="$3"; shift 3
  # The bridge is a daemon shared by every client and keeps the JVM that started it.
  # Unix socket names must fit within 107 bytes on Linux. Keep compiler
  # temporary directories short even when the results directory is long.
  local env_tmp
  env_tmp="$(mktemp -d /tmp/jdtls-parity-${name}.XXXXXX)" || exit 1
  printf '%s\n' "$env_tmp" >"$OUT/$name.tmpdir"
  python3 scripts/parity-results.py stop-bridge "$env_tmp"
  echo "== $name (JAVA_HOME=$java_home, threads=$threads)"
  # A cold bridge daemon answers the first requests of the first test files with empty results
  # (code actions, quick assists). Start it with a small suite so the real run sees a warm one.
  JAVA_HOME="$java_home" PATH="$java_home/bin:$PATH" TMPDIR="$env_tmp" \
    cargo test --test handlers_sort_members_action_test >"$OUT/$name-warmup.log" 2>&1
  JAVA_HOME="$java_home" PATH="$java_home/bin:$PATH" TMPDIR="$env_tmp" RUST_TEST_THREADS="$threads" \
    cargo test --no-fail-fast "$@" >"$OUT/$name.log" 2>&1
  echo "$?" >"$OUT/$name.exit"
  python3 scripts/parity-results.py restore "$OUT"
  python3 scripts/parity-results.py stop-bridge "$env_tmp"
  echo "   cargo exit $(cat "$OUT/$name.exit"); log: $OUT/$name.log"
}

# This recording includes attached JDK source ranges and Java 22 constructs.
# Run it only in jdk25src; skipping its exact name leaves all other tests enabled.
run_env jdk25 "$JDK25_NOSRC" 4 -- --skip test_extra_language_features_match_oracle_recording
run_env jdk21 "$JDKS/jdk21" 3 -- --skip test_extra_language_features_match_oracle_recording
run_env jdk25src "$JDKS/jdk25" 4 --test jvm_configuration_regressions --test extra_language_features

echo "== failing in every environment that ran them:"
python3 scripts/parity-results.py report "$OUT"
status=$?
echo "(logs in $OUT)"
exit "$status"

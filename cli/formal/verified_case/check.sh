#!/usr/bin/env bash
# Bounded TLC check for the CLI request/response protocol and its mutants.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(git -C "$here" rev-parse --show-toplevel)"
work="$root/cli/target/tla/verified_case"
jar="${TLA_JAR:-$root/cli/target/tla/tla2tools-1.7.4.jar}"
sha="936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"
mkdir -p "$work" "$(dirname "$jar")"
jar="$(cd "$(dirname "$jar")" && pwd)/$(basename "$jar")"
if [[ ! -f "$jar" ]]; then
  curl -fsSL -o "$jar.tmp" https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar
  mv "$jar.tmp" "$jar"
fi
echo "$sha  $jar" | shasum -a 256 -c --quiet
cp "$here/VerifiedCase.tla" "$work/"
run_check() {
  local mutation="$1" property="$2"
  printf 'SPECIFICATION Spec\nCONSTANT Mutation = "%s"\nINVARIANT %s\n' "$mutation" "$property" > "$work/$mutation.cfg"
  (cd "$work" && java -cp "$jar" tlc2.TLC -workers 1 -deadlock -cleanup -config "$mutation.cfg" VerifiedCase.tla) > "$work/$mutation.out" 2>&1
}
for property in CaseRoute LegacyRoute CaseAtMostOnce CaseSuccessAcknowledged; do
  run_check none "$property" || { cat "$work/none.out"; exit 1; }
  echo "PASS: $property"
done
for pair in wrong_case_route:CaseRoute wrong_legacy_route:LegacyRoute follow_redirect:CaseRoute retry_401:CaseAtMostOnce accept_200:CaseSuccessAcknowledged accept_bad_ack:CaseSuccessAcknowledged; do
  mutation="${pair%%:*}"; property="${pair#*:}"
  if run_check "$mutation" "$property"; then
    echo "SURVIVED: $mutation" >&2; exit 1
  fi
  if ! grep -q "Invariant $property is violated" "$work/$mutation.out"; then
    cat "$work/$mutation.out"; exit 1
  fi
  echo "CAUGHT: $mutation"
done
{
  git -C "$root" rev-parse HEAD
  git -C "$root" status --short
  shasum -a 256 "$here/VerifiedCase.tla" "$root/cli/src/ops_cli.rs" "$root/cli/src/client.rs" "$root/cli/tests/coding_job_create.rs" "$jar"
} > "$work/evidence.txt"

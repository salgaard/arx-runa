#!/usr/bin/env sh
set -eu

command="${1:-}"
case "$command" in
  ok)
    shift
    echo "${1:-ok}"
    exit 0
    ;;
  status)
    shift
    code="${1:-1}"
    shift || true
    echo "${1:-error}" 1>&2
    exit "$code"
    ;;
  sleep)
    sleep 10
    exit 0
    ;;
  write-later)
    sleep 1
    echo done >"$2"
    exit 0
    ;;
  *)
    echo "unknown command" 1>&2
    exit 2
    ;;
esac

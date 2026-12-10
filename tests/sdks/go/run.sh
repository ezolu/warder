# Go cannot run code that it gets as text, so the snippet is built into the application first.
set -e
if [ "$MODE" = snippet ]; then
  printf 'package main\n\nimport (\n\t"log"\n\t"time"\n\n\t"github.com/getsentry/sentry-go"\n)\n\nfunc snippet(steps func()) {\n%s\nsteps()\n}\n' "$SNIPPET" > snippet.go
  go build -o shop .
fi
exec ./shop

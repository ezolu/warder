# Rust cannot run code that it gets as text, so the snippet is built into the application first.
set -e
if [ "$MODE" = snippet ]; then
  printf 'pub fn run(steps: fn()) {\n%s\nsteps();\n}\n' "$SNIPPET" > src/snippet.rs
  cargo build --locked --offline --quiet
fi
exec target/debug/shop

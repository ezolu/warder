# Java cannot run code that it gets as text, so the snippet is built into the application first: in a
# class of its own, with its imports above that.
set -e
if [ "$MODE" = snippet ]; then
  {
    printf '%s\n' "$SNIPPET" | grep '^import ' || true
    printf 'class Snippet {\n  static void run(Runnable steps) {\n'
    printf '%s\n' "$SNIPPET" | grep -v '^import '
    printf '    steps.run();\n  }\n}\n'
  } > Snippet.java
  javac -cp 'lib/*:classes' -d classes Snippet.java
fi
exec java -cp 'lib/*:classes' App

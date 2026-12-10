# .NET cannot run code that it gets as text, so the snippet is built into the application first.
set -e
if [ "$MODE" = snippet ]; then
  printf '%s\nShop.App.Steps();\n' "$SNIPPET" > Program.cs
  dotnet build --no-restore --nologo --verbosity quiet --output bin >&2
fi
exec dotnet bin/shop.dll

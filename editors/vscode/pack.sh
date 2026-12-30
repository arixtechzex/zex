#!/bin/sh
# Makes zex-<version>.vsix without npm or vsce: a .vsix is a zip with
# extension.vsixmanifest and [Content_Types].xml at the top and the extension
# under extension/, in that order and without entries for directories (as vsce
# makes them). Only /bin/sh, sed and /usr/bin/zip.
#
#   editors/vscode/pack.sh [out-dir]     (default: dist/ next to this)
#
# It does not install the extension anywhere.

set -eu
# The tools of the system, not others of the same name earlier on PATH.
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
# Times in a zip are local: the same for everyone.
TZ=UTC
export TZ

HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:-"$HERE/dist"}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

field() {
  sed -n "s/^  \"$1\": \"\(.*\)\",\$/\1/p" "$HERE/package.json" | head -n 1
}
engine() {
  sed -n 's/^  "engines": { "vscode": "\(.*\)" },$/\1/p' "$HERE/package.json" | head -n 1
}
# The items of a list of texts that is on one line, with commas between them.
list() {
  sed -n "s/^  \"$1\": \[\"\(.*\)\"\],\$/\1/p" "$HERE/package.json" | head -n 1 | sed 's/", "/,/g'
}
xml() {
  printf '%s' "$1" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g'
}

NAME=$(field name)
VERSION=$(field version)
PUBLISHER=$(field publisher)
DISPLAY=$(field displayName)
DESCRIPTION=$(field description)
ENGINE=$(engine)
CATEGORIES=$(list categories)
KEYWORDS=$(list keywords)
# As vsce: the keywords, then what the extension brings. `__ext_zex` is how the
# Marketplace finds an extension for a `.zex` file. `zex`, the id of the
# language, is a keyword already.
TAGS="$KEYWORDS,snippet,Zex,__ext_zex"
FLAGS=Public
if grep -q '^  "preview": true,$' "$HERE/package.json"; then FLAGS="Public Preview"; fi
for v in NAME VERSION PUBLISHER DISPLAY ENGINE CATEGORIES KEYWORDS; do
  eval "x=\$$v"
  if [ -z "$x" ]; then
    echo "pack.sh: no $v in package.json" >&2
    exit 1
  fi
done

# What goes in: what the extension runs and reads, not its tests and tools.
FILES="package.json extension.js language-configuration.json README.md CHANGELOG.md
src/client.js src/convert.js src/features.js src/find.js src/rpc.js src/static.js
syntaxes/zex.tmLanguage.json snippets/zex.json data/stdlib.json
icons/zex-dark.svg icons/zex-light.svg icons/zex.png"
for f in $FILES LICENSE; do
  if [ ! -f "$HERE/$f" ]; then
    echo "pack.sh: $f is missing" >&2
    exit 1
  fi
done

STAGE=$(mktemp -d "$OUT/.zex-vsix.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/extension"
for f in $FILES; do
  mkdir -p "$STAGE/extension/$(dirname "$f")"
  cp "$HERE/$f" "$STAGE/extension/$f"
done
# As vsce names them; of the licence, because the content types go by extension.
cp "$HERE/LICENSE" "$STAGE/extension/LICENSE.txt"
mv "$STAGE/extension/README.md" "$STAGE/extension/readme.md"
mv "$STAGE/extension/CHANGELOG.md" "$STAGE/extension/changelog.md"

cat > "$STAGE/extension.vsixmanifest" <<EOF
<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011" xmlns:d="http://schemas.microsoft.com/developer/vsx-schema-design/2011">
  <Metadata>
    <Identity Language="en-US" Id="$(xml "$NAME")" Version="$(xml "$VERSION")" Publisher="$(xml "$PUBLISHER")" />
    <DisplayName>$(xml "$DISPLAY")</DisplayName>
    <Description xml:space="preserve">$(xml "$DESCRIPTION")</Description>
    <Tags>$(xml "$TAGS")</Tags>
    <Categories>$(xml "$CATEGORIES")</Categories>
    <GalleryFlags>$FLAGS</GalleryFlags>
    <Properties>
      <Property Id="Microsoft.VisualStudio.Code.Engine" Value="$(xml "$ENGINE")" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionDependencies" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionPack" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExtensionKind" Value="workspace" />
      <Property Id="Microsoft.VisualStudio.Code.LocalizedLanguages" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.EnabledApiProposals" Value="" />
      <Property Id="Microsoft.VisualStudio.Code.ExecutesCode" Value="true" />
      <Property Id="Microsoft.VisualStudio.Services.GitHubFlavoredMarkdown" Value="true" />
      <Property Id="Microsoft.VisualStudio.Services.Content.Pricing" Value="Free"/>
    </Properties>
    <License>extension/LICENSE.txt</License>
    <Icon>extension/icons/zex.png</Icon>
  </Metadata>
  <Installation>
    <InstallationTarget Id="Microsoft.VisualStudio.Code"/>
  </Installation>
  <Dependencies/>
  <Assets>
    <Asset Type="Microsoft.VisualStudio.Code.Manifest" Path="extension/package.json" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.Details" Path="extension/readme.md" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.Changelog" Path="extension/changelog.md" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Content.License" Path="extension/LICENSE.txt" Addressable="true" />
    <Asset Type="Microsoft.VisualStudio.Services.Icons.Default" Path="extension/icons/zex.png" Addressable="true" />
  </Assets>
</PackageManifest>
EOF

printf '%s' '<?xml version="1.0" encoding="utf-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension=".json" ContentType="application/json"/><Default Extension=".vsixmanifest" ContentType="text/xml"/><Default Extension=".js" ContentType="application/javascript"/><Default Extension=".md" ContentType="text/markdown"/><Default Extension=".txt" ContentType="text/plain"/><Default Extension=".svg" ContentType="image/svg+xml"/><Default Extension=".png" ContentType="image/png"/></Types>' > "$STAGE/[Content_Types].xml"

VSIX="$OUT/$NAME-$VERSION.vsix"
rm -f "$VSIX"
(
  cd "$STAGE"
  # The same files give the same bytes: one time for all, and a fixed order.
  find . -type f -exec chmod 644 {} + -exec touch -t 202601010000 {} +
  # -X: no extra attributes of the Mac; -D: no entries for directories.
  /usr/bin/zip -q -X -D "$VSIX" extension.vsixmanifest "[Content_Types].xml"
  find extension -type f | LC_ALL=C sort | /usr/bin/zip -q -X -D "$VSIX" -@
)
echo "$VSIX"

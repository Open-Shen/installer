# autopatch.openshen.net API

What the Open Shen installer needs from `https://autopatch.openshen.net`. Everything is a plain
`GET` over HTTPS. No auth, no cookies, no request body.

## Conventions

| Thing | Rule |
| --- | --- |
| `{version}` | A release version string such as `0.4.0` or `0.4.0-rc.1`. Matches `^[0-9A-Za-z][0-9A-Za-z.+-]*$`. Never the literal `latest` in a manifest. |
| `latest` | Accepted wherever `{version}` is. Must serve the same bytes as the manifest's `latest` entry. |
| Download responses | `200` with the raw file bytes, `Content-Type: application/octet-stream`, and a `Content-Length` (the installer draws its progress bar from it). A `302`/`307` redirect to a CDN is fine; the installer follows redirects. |
| Manifest responses | `200`, `Content-Type: application/json`, UTF-8, the schema below. |
| Errors | `404` for an unknown platform, edition or version. `400` for a missing or bad `edition`. The installer shows the status code, plus the first 1024 bytes of a `text/plain` body, trimmed, as the reason. |
| Caching | Concrete-version downloads are immutable: `Cache-Control: public, max-age=31536000, immutable`. `latest` downloads and all manifests: `max-age=300` or less. |
| User-Agent | The installer sends `open-shen-installer/<installer version> (<os>-<arch>)`. Informational only. |

## Downloads

| # | Path | Returns | Installed as |
| --- | --- | --- | --- |
| 1 | `/bin/{platform}/{version}` | `open-shen-bin`, the all-in-one server executable | `open-shen.exe` (Windows) / `open-shen` (Linux, chmod 755) in the install dir |
| 2 | `/client/{version}?edition={edition}` | `open-shen-client`, a Windows DLL (the game runs under Wine on Linux too) | `Astrolabe.dll` in `<game>/(GenshinImpact_Data\|YuanShen_Data)/Plugins/` |
| 3 | `/compass/{platform}/{version}` | `ys-compass`, the launcher executable | `ys-compass.exe` / `ys-compass` in the install dir |
| 4 | `/resources/{version}` | Server data as a `.zip` | `resources.zip` in the user data dir |
| 5 | `/gm/{version}` | `gm_overlay.dll`, the GM panel, a Windows DLL | `mods/open-shen-gm.dll` in the game folder |

Allowed values:

| Parameter | Values |
| --- | --- |
| `{platform}` for `/bin` | `windows-x86`, `linux-x86`, `linux-arm64` |
| `{platform}` for `/compass` | `windows-x86`, `linux-x86` (no ARM build; the installer hides the launcher option on `linux-arm64`) |
| `edition` for `/client` | `offline` (game starts the local server through the registry keys), `patch` (plain client mod). Required. |

`x86` means x86-64.

## Manifests

One manifest per downloadable stream. The installer reads it to list versions in its version
picker and to verify the file it downloaded.

| Manifest path | Describes |
| --- | --- |
| `/manifest/bin/{platform}` | `/bin/{platform}/*` |
| `/manifest/client?edition={edition}` | `/client/*?edition={edition}` |
| `/manifest/compass/{platform}` | `/compass/{platform}/*` |
| `/manifest/resources` | `/resources/*` |
| `/manifest/gm` | `/gm/*` |

### Example

`GET /manifest/bin/linux-x86`

```json
{
  "schema": 1,
  "latest": "0.4.0",
  "versions": [
    {
      "version": "0.4.0",
      "sha256": "9f2c1c0e5b7a4d3e8f6a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f6a",
      "size": 18432512,
      "released": "2026-11-30T18:00:00Z"
    },
    {
      "version": "0.3.2",
      "sha256": "0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f9",
      "size": 18120704,
      "released": "2026-10-12T09:30:00Z"
    }
  ]
}
```

### Rules

- `versions` is ordered newest first. The installer shows it in that order under a `Latest` entry.
- `latest` must name an entry in `versions`.
- `sha256` is the lowercase hex SHA-256 of the exact bytes the matching download path serves.
- `size` is the byte length of those bytes and must equal the download's `Content-Length`.
- `released` is RFC 3339 UTC. Shown to the user, never used for ordering.
- Removing a version from `versions` hides it from the picker; its download path may keep working.
- Unknown fields are ignored, so fields can be added without bumping `schema`. Bump `schema` only
  for a breaking change; the installer treats a `schema` it does not know as "no manifest".

### JSON Schema

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "$id": "https://autopatch.openshen.net/schema/manifest-1.json",
  "title": "Open Shen autopatch manifest",
  "type": "object",
  "required": ["schema", "latest", "versions"],
  "properties": {
    "schema": { "const": 1 },
    "latest": { "$ref": "#/$defs/version" },
    "versions": {
      "type": "array",
      "minItems": 1,
      "items": {
        "type": "object",
        "required": ["version", "sha256", "size"],
        "properties": {
          "version": { "$ref": "#/$defs/version" },
          "sha256": { "type": "string", "pattern": "^[0-9a-f]{64}$" },
          "size": { "type": "integer", "minimum": 1 },
          "released": { "type": "string", "format": "date-time" }
        }
      }
    }
  },
  "$defs": {
    "version": {
      "type": "string",
      "pattern": "^[0-9A-Za-z][0-9A-Za-z.+-]*$",
      "not": { "const": "latest" }
    }
  }
}
```

## How the installer uses this

1. Fetch the manifest for each stream it will install (10 s timeout).
2. User picked `Latest`: resolve it to `manifest.latest`, then download the concrete path
   (`/bin/linux-x86/0.4.0`, not `/bin/linux-x86/latest`) so the bytes match the hash.
3. Verify `size` and `sha256`. A mismatch fails the install and nothing is written.
4. Manifest unreachable or unknown `schema`: the picker offers only `Latest`, the installer downloads
   the `latest` path and logs that the file was not verified.
5. A custom resources link (user-supplied URL) skips the manifest entirely and is never verified.

## Minimum to ship

All four download paths plus all four manifests, for every platform and edition in the tables.
A stream with no release yet should still return a manifest only once it has one; until then the
download and manifest both `404`, and the installer reports that component as unavailable.

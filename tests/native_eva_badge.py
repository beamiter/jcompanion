"""Default-Cat native badge raster checks for the private X11 jsh fixture.

These reviewed PNG masks cover the fixture's fixed 1x monospace font profiles.
This is an exact golden-image comparison, with position independent discovery,
not an OCR service. Changed fonts, scaling or unexpected glyphs fail closed.
Color is compared along the known Effect-ink/background blend direction so
antialias fringes and background intensity do not become body/status evidence.
A body palette match is required separately before interpreting no badge as idle.
"""

import hashlib

from PIL import Image

# Rows are bitmasks, top to bottom. Immutable references were reviewed against
# clean native screenshots, including a stable 7-sample Frost failure timeline.
BADGE_MASKS = {
    "aether": {
        "failure": (
            34,
            (
                "300000003",
                "23d1c8011",
                "223888011",
                "222888011",
                "23a888011",
                "227888001",
                "324dcf013",
            ),
        ),
        "running": (
            30,
            (
                "30000003",
                "27eb6001",
                "26eb6001",
                "27ebe0c1",
                "26ebe031",
                "26ebe031",
                "367b60c3",
            ),
        ),
        "success": (
            25,
            (
                "1800003",
                "13b6001",
                "16bc021",
                "16f8021",
                "16f80f9",
                "16b4021",
                "1bb6023",
            ),
        ),
    },
    "ember": {
        "failure": (
            49,
            (
                "1c0000000000f",
                "10fcc7cc00103",
                "10c0e18c00103",
                "10c1e18c00103",
                "10f9e18c00103",
                "10c1218c00103",
                "10c3f18c00103",
                "10c3318c00003",
                "10c317cf80103",
                "1c0000000000f",
            ),
        ),
        "running": (
            42,
            (
                "38000000007",
                "21f66cc0003",
                "21366ec0003",
                "21366ec0703",
                "21366ec03c3",
                "21e66fc00e3",
                "21366dc03c3",
                "21176dc0703",
                "211bcdc0003",
                "38000000007",
            ),
        ),
        "success": (
            35,
            (
                "700000007",
                "41ecc0001",
                "43ed80001",
                "432f00181",
                "423f00181",
                "423f007f1",
                "432d80181",
                "43ecc0181",
                "41ecc0001",
                "700000007",
            ),
        ),
    },
    "frost": {
        "failure": (
            44,
            (
                "c78c7900080",
                "840c2100086",
                "841c2100083",
                "87942100083",
                "841e2100083",
                "84322100003",
                "842271e0083",
                "c0000000003",
                "7",
            ),
        ),
        "running": (
            38,
            (
                "31ccb20000",
                "216cba0006",
                "216cba0183",
                "21ccba0063",
                "214cb600c3",
                "2165b60103",
                "2127360003",
                "3000000003",
                "7",
            ),
        ),
        "success": (
            32,
            (
                "c7360000",
                "8cb40006",
                "8cb80083",
                "8cb801e3",
                "8cbc0083",
                "8cb40083",
                "87360003",
                "c0000003",
                "7",
            ),
        ),
    },
}

REFERENCE_PNG_SHA256 = {
    "aether": {
        "failure": "c3a9a1cd316f902880d737192b6487d96c3559e0d2a9e0e197c1707be8a76d4e",
        "running": "7fd660ef26bdb2c882693766217e53db3177cdb8d47d40d2f094f1c463bbef1a",
        "success": "f4900f2148282a47344842247ae01010bba30cf1ebace9bfd83c8e939dd9639d",
    },
    "ember": {
        "failure": "94c3975fe2c67bee2cbb59e27cb536c350ad06aaf1e489a1d18b0d775f392760",
        "running": "c6543d275ba8e1259c6cfe62f5ba45afc502506040226886b51902e6dc336b51",
        "success": "a7b48f65931c21bd3facd1943d28ef23b1c6f038efcfbe44863d5223d30a4210",
    },
    "frost": {
        "failure": "da168bab323cbbd1cb9a27475ea11dc5081679e59222723e5cf5f6b46b5c7e1e",
        "running": "47a8d95d0b9c914e42c48f22c6225006b6f81909d5279e63c505423e8baf1165",
        "success": "43f09f4893cb3925f076a4cad9f2c3f0563d03b7c7c1b8cf8451aead27cbd717",
    },
}


def badge_region(app, geometry):
    x, y, width, height = (geometry[key] for key in ("x", "y", "width", "height"))
    if app == "aether":
        return x, y + max(0, height - 85), x + min(width, 250), y + height
    if app == "frost":
        return x, y + max(0, height - 400), x + min(width, 350), y + height
    if app == "ember":
        return x + max(0, width - 500), y + max(0, height - 450), x + width, y + height
    raise ValueError("Unsupported native badge font profile")


def _effect_bands(image, region):
    crop = image.convert("RGB").crop(region)
    background = max(
        crop.getcolors(crop.width * crop.height), key=lambda pair: pair[0]
    )[1]
    direction = tuple(ink - bg for ink, bg in zip((255, 177, 201), background))
    norm = sum(value * value for value in direction)
    if not norm:
        return []
    hits = {}
    pixels = crop.load()
    for y in range(crop.height):
        row = set()
        for x in range(crop.width):
            color = pixels[x, y]
            if color[0] <= color[1] or color[2] <= color[1]:
                continue
            delta = tuple(value - bg for value, bg in zip(color, background))
            alpha = sum(a * b for a, b in zip(delta, direction)) / norm
            # Keep the glyph core, with a relative hue tolerance. Native AA
            # colors need not equal the authored ink byte for byte.
            if not 0.25 <= alpha <= 1.2:
                continue
            residual = sum((a - alpha * b) ** 2 for a, b in zip(delta, direction))
            if residual <= (0.12 * alpha) ** 2 * norm:
                row.add(x)
        if row:
            hits[y] = row
    groups = []
    for y in hits:
        if not groups or y > groups[-1][-1] + 1:
            groups.append([y])
        else:
            groups[-1].append(y)
    bands = []
    for ys in groups:
        left = min(min(hits[y]) for y in ys)
        right = max(max(hits[y]) for y in ys) + 1
        width = right - left
        rows = tuple(
            format(sum(1 << (width - 1 - (x - left)) for x in hits[y]), "x") for y in ys
        )
        bands.append((left + region[0], ys[0] + region[1], width, rows))
    return bands


def observe_badge(image, app, geometry, body_visible):
    """Return observed raster status; caller retains image and checks its time."""
    if not body_visible:
        return {"observed": "no_body", "bands": []}
    if not isinstance(image, Image.Image):
        with Image.open(image) as opened:
            return observe_badge(opened, app, geometry, body_visible)
    references = BADGE_MASKS[app]
    minimum_width = min(width for width, _ in references.values())
    minimum_height = min(len(rows) for _, rows in references.values())
    bands = []
    for x, y, width, rows in _effect_bands(image, badge_region(app, geometry)):
        # Small separated stars/tail accents are not a text badge.
        if width < minimum_width or len(rows) < minimum_height:
            continue
        matches = [
            name for name, reference in references.items() if reference == (width, rows)
        ]
        bands.append(
            {
                "bounds": [x, y, x + width, y + len(rows)],
                "matches": matches,
                "raster_sha256": hashlib.sha256(
                    str((width, rows)).encode()
                ).hexdigest(),
            }
        )
    if not bands:
        observed = "idle"
    elif len(bands) == 1 and len(bands[0]["matches"]) == 1:
        observed = bands[0]["matches"][0]
    else:
        observed = "unrecognized"
    return {"observed": observed, "bands": bands}


def verify_badge(image, app, geometry, body_visible, expected):
    result = observe_badge(image, app, geometry, body_visible)
    result.update(expected=expected, matched=result["observed"] == expected)
    return result

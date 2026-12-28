"""The pixel-art box around links in the docs page list, drawn as CSS border images.

Each frame is 17 by 17 pixels, shown at twice that size. The corners are kept as
drawn; the middle two pixels repeat, so the box fits a link of any size.
"""
from urllib.parse import quote

SIZE, FRONT, DEEP = 17, 12, 5


def frame(depth, pushed, edge, face, shade):
    """One picture: a box `depth` pixels deep, its front pushed in by `pushed`."""
    at = DEEP - pushed  # top left corner of the front
    last = FRONT - 1

    def front(x, y):
        # a rectangle without its corner pixels
        return 0 <= x < FRONT and 0 <= y < FRONT and not (x in (0, last) and y in (0, last))

    def solid(x, y):
        return any(front(x - at + k, y - at + k) for k in range(depth + 1))

    def colour(x, y):
        if not solid(x, y):
            return None
        fx, fy = x - at, y - at
        around = ((1, 0), (-1, 0), (0, 1), (0, -1))
        if front(fx, fy):
            if not all(front(fx + a, fy + b) for a, b in around):
                return edge
            # a dotted shadow inside the bottom and right edges
            low = fy == last - 1 and x % 2 or fx == last - 1 and y % 2
            return shade if low else face
        if not all(solid(x + a, y + b) for a, b in around) or fx == fy:
            return edge
        # the light comes from above: a checkerboard on top, half as many dots on the side
        lit = (x + y) % 2 == 0 if fx > fy else x % 2 == 0 and y % 2 == 0
        return edge if lit else "#0a0a0a"

    paths = {}
    for y in range(SIZE):
        x = 0
        while x < SIZE:
            c, start = colour(x, y), x
            while x < SIZE and colour(x, y) == c:
                x += 1
            if c:
                paths[c] = paths.get(c, "") + f"M{start} {y}h{x - start}v1h-{x - start}z"
    body = "".join(f"<path fill='{c}' d='{d}'/>" for c, d in paths.items())
    svg = (f"<svg xmlns='http://www.w3.org/2000/svg' width='{SIZE * 2}' height='{SIZE * 2}' "
           f"viewBox='0 0 {SIZE} {SIZE}' shape-rendering='crispEdges'>{body}</svg>")
    return 'url("data:image/svg+xml,' + quote(svg, safe=" ='/:") + '")'


def css():
    hover, here = ("#8c8c8c", "#101010", "#3a3a3a"), ("#ededed", "#161616", "#5a5a5a")
    frames = {"low": frame(1, 0, *hover), "mid": frame(3, 0, *hover), "up": frame(5, 0, *hover),
              "down": frame(1, 4, *hover), "here": frame(5, 0, *here), "here-down": frame(1, 4, *here)}
    return "\n.side{" + ";".join(f"--box-{n}:{u}" for n, u in frames.items()) + "}\n"

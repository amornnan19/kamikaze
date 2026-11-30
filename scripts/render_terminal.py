"""Render a tmux `capture-pane -e` dump as an HTML terminal window (Catppuccin Frappé).

Used by scripts/screenshots.sh: render_terminal.py IN.ans OUT.html TITLE
"""
import html
import re
import sys

PAL = {
    0: "#51576d", 1: "#e78284", 2: "#a6d189", 3: "#e5c890",
    4: "#8caaee", 5: "#f4b8e4", 6: "#81c8be", 7: "#b5bfe2",
    8: "#737994", 9: "#ea999c", 10: "#a6d189", 11: "#e5c890",
    12: "#8caaee", 13: "#f4b8e4", 14: "#99d1db", 15: "#a5adce",
}
FG, BG = "#c6d0f5", "#303446"

src, out, title = sys.argv[1], sys.argv[2], sys.argv[3]
text = open(src, encoding="utf-8").read().rstrip("\n")

state = dict(fg=None, bg=None, bold=False, dim=False, ul=False, rev=False)


def apply(codes):
    it = iter(codes or [0])
    for c in it:
        if c == 0:
            state.update(fg=None, bg=None, bold=False, dim=False, ul=False, rev=False)
        elif c == 1: state["bold"] = True
        elif c == 2: state["dim"] = True
        elif c == 4: state["ul"] = True
        elif c == 7: state["rev"] = True
        elif c == 22: state["bold"] = state["dim"] = False
        elif c == 24: state["ul"] = False
        elif c == 27: state["rev"] = False
        elif 30 <= c <= 37: state["fg"] = PAL[c - 30]
        elif c == 39: state["fg"] = None
        elif 40 <= c <= 47: state["bg"] = PAL[c - 40]
        elif c == 49: state["bg"] = None
        elif 90 <= c <= 97: state["fg"] = PAL[c - 90 + 8]
        elif 100 <= c <= 107: state["bg"] = PAL[c - 100 + 8]
        elif c in (38, 48):
            kind = next(it, None)
            if kind == 5:
                n = next(it, 0)
                col = PAL.get(n, FG)
            elif kind == 2:
                col = "#%02x%02x%02x" % (next(it, 0), next(it, 0), next(it, 0))
            else:
                continue
            state["fg" if c == 38 else "bg"] = col


def style():
    fg, bg = state["fg"] or FG, state["bg"]
    if state["rev"]:
        fg, bg = (state["bg"] or BG), (state["fg"] or FG)
    s = f"color:{fg};"
    if bg: s += f"background:{bg};"
    if state["bold"]: s += "font-weight:700;"
    if state["dim"]: s += "opacity:.6;"
    if state["ul"]: s += "text-decoration:underline;"
    return s


parts = []
for tok in re.split(r"(\x1b\[[0-9;]*m)", text):
    m = re.fullmatch(r"\x1b\[([0-9;]*)m", tok)
    if m:
        apply([int(x) if x else 0 for x in m.group(1).split(";")])
    elif tok:
        parts.append(f'<span style="{style()}">{html.escape(tok)}</span>')

page = f"""<!doctype html><meta charset="utf-8">
<style>
html,body{{margin:0;background:#232634}}
.win{{margin:28px;border-radius:12px;background:{BG};box-shadow:0 18px 50px rgba(0,0,0,.45);overflow:hidden;display:inline-block}}
.bar{{height:34px;background:#292c3c;display:flex;align-items:center;padding:0 14px;gap:8px;font:13px -apple-system,sans-serif;color:#a5adce}}
.dot{{width:12px;height:12px;border-radius:50%}}
.t{{flex:1;text-align:center;margin-right:52px}}
pre{{margin:0;padding:14px 18px 18px;width:120ch;font:14px/1.35 "JetBrains Mono","SF Mono",Menlo,monospace;color:{FG};white-space:pre}}
</style>
<div class="win"><div class="bar"><span class="dot" style="background:#e78284"></span><span class="dot" style="background:#e5c890"></span><span class="dot" style="background:#a6d189"></span><span class="t">{html.escape(title)}</span></div><pre>{''.join(parts)}</pre></div>
"""
open(out, "w", encoding="utf-8").write(page)

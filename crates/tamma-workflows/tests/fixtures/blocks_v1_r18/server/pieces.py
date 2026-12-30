#!/usr/bin/env python3
"""Which parts of the form a flow uses, at every depth of its maps, and the piece it needs. The checker (`--piece N`) and the server refuse the rest (`not_built_yet`).
python3 -I pieces.py <flow.json>...    python3 -I pieces.py --text 1    prints CONTRACT.md without what comes with a later piece"""
import json, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from shape import ACTIONS, TOOLS, keys, tools
_P = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), 'pieces.json')))
PIECE = {f: int(n) for n in _P if n.isdigit() for f in _P[n]}
FIELD = {x: x for x in ('for_each', 'opens', 'progress', 'main_moved', 'reviewer', 'needs', 'takes_words', 'lines', 'check', 'without_it', 'on_failed', 'actions')} | {'waits_for': 'a look that waits', 'of': 'lists', 'entry_of': 'one entry of a result', 'action_keys': 'several keys'}
def uses(spec):
    """{part of the form: where it is used first}"""
    out = {}; parts = spec.get('parts', {}); talk = spec['on_message']; own = {talk} if talk in parts else set() # the one part for messages comes earlier, parts of its own don't
    def f(what, where): out.setdefault(what, where)
    f('several blocks' if len(spec['stages']) > 1 else 'one block alone', 'flow'); f('on_message' if own else 'message beside', 'flow')
    if spec.get('on_failed', 'none') != 'none': f('on_failed', 'flow') # `none` is the app's own help, as without the field
    if spec.get('inputs'): f('inputs', 'flow')
    if spec.get('loops'): f('outer counters', 'flow')
    for n, x in spec.get('settings', {}).items():
        if x.get('type') == 'word': f('word settings', f'setting {n}')
    for n in sorted(set(parts) - own): f('on_failed' if n == spec.get('on_failed') else 'parts', f'part {n}')
    def ways(t, at):
        if isinstance(t, dict):
            if 'if' in t: f('if', at); f('lines', at) if 'any' in t['if'] else f('word settings', at) if 'setting' in t['if'] else None
            if 'end' in t and 'loop' in t: f('a counted ending', at)
            for v in t['set'].values() if 'set' in t else ():
                if type(v) is dict and set(v) & {'run', 'count'}: f('the id of a run' if 'run' in v else 'the length of a list', at)
            for k in ('then', 'else', 'outside'):
                if k in t: ways(t[k], at)
    for b in spec['stages']:
        if type(b['inside'].get('on_message')) is dict: f('on_message', b['stage_id'])
        for x in b['state'].values(): f('field filled by the app' if 'action' in x else 'state', b['stage_id'])
        for t in b['routes'].values(): ways(t, b['stage_id'])
    for at, m in [(b['stage_id'], b['inside']) for b in spec['stages']] + [(f'part {n}', p) for n, p in parts.items()]:
        for c in m.get('loops', {}).values():
            f('inner counters', at)
            if 'state' in c: f('counter kept in state', at)
            if 'list' in c['max']: f('list of a message' if c['max']['list'] == 'message_parts' else 'lists', at)
        for s in m['stages']:
            w = f"{at}/{s['stage_id']}"; k = s.get('kind')
            if k == 'ask': f('ask ' + s['who'], w)
            elif k == 'next': f('list of a message' if s['list'] == 'message_parts' else 'lists', w)
            elif k: f(k, w)
            else: f('parts', w)
            if 'failed' in s['options'] and 'failed' not in s['routes']: f("the app's standard help", w)
            for x, what in FIELD.items():
                if x in s and (x, s[x]) != ('on_failed', 'none'): f(what, w)
            if s.get('work') == 'read_message': f('reading a message', w)
            if any(TOOLS.get(t, {}).get('public') for t in tools(s)): f('reading public things', w)
            if type(s.get('allowed_tools')) is dict: f('tools for each part of the work', w)
            if any(len(ACTIONS.get(a, {}).get('action_keys', ())) > 1 for a in s.get('actions', [])): f('several keys', w)
            if any('ended_by' in ACTIONS.get(a, {}) for a in s.get('actions', [])): f('ended_by', w)
            if 'change_wanted' in s['options']: f('change_wanted', w)
            for t in [*s['routes'].values(), s.get('without_it')]: ways(t, w)
    return out
def piece(spec): return max(PIECE[f] for f in uses(spec))
def later(spec, have): return [f'{f} (piece {PIECE[f]}): {at}' for f, at in uses(spec).items() if PIECE[f] > have]
def text(t, have):
    """the text without the lines, bullets, rows and chapters that are marked with a later piece"""
    out = []; hide = None; fence = False # hide: ('#', level), ('-', indent) or ('`',): what is left out until its end
    for l in t.split('\n'):
        m = re.match(r'(#+ (?:\d+\. )?|\s*- |\| |)\[([23])\] ', l) or re.match(r'(```)json \[([23])\]', l); level = len(l) - len(l.lstrip('#')) if not fence else 0
        if l.startswith('```'): fence = not fence
        if hide:
            if hide[0] == '`': hide = hide if fence else None; continue
            if not (hide[0] == '#' and 0 < level <= hide[1] or hide[0] == '-' and (not l.strip() or len(l) - len(l.lstrip()) <= hide[1])): continue
            hide = None
        if m and int(m[2]) > have: hide = ('`',) if fence else ('#', level) if level else ('-', len(l) - len(l.lstrip())) if '- ' in m[1] else None; continue
        out.append(l)
    return '\n'.join(out)
if __name__ == '__main__':
    if sys.argv[1:2] == ['--text']:
        if sys.argv[2:] not in (['1'], ['2'], ['3']): sys.exit('--text needs 1, 2 or 3')
        print(text(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), 'CONTRACT.md')).read(), int(sys.argv[2]))); sys.exit()
    from check import load, shape
    for p in sys.argv[1:]:
        try: d = load(p); bad = shape(d)
        except (ValueError, OSError) as e: bad = [('no file', e)]
        if bad: print(f'{os.path.basename(p)}: no flow, {bad[0][0]}: {bad[0][1]}'); continue
        f = uses(d); print(piece(d), os.path.basename(p), {n: sorted(x for x in f if PIECE[x] == n) for n in (2, 3) if any(PIECE[x] == n for x in f)})

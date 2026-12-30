#!/usr/bin/env python3
"""ONE map of the whole flow, and the one question every rule asks on it: can X be reached from Y without passing Z?
Parts are opened where they are called, repair parts at every step they repair, and the ways go on over the borders of the blocks.
A place is a tuple such as ('flow', block, step) or ('flow', block, calling step, step of the part). An ending is ('=', 'flow', word), or
('=', 'message', word) for the part that reads a message. What the checker notes about a way stands in fields of its own (`marks`,
`counts`, ...), so no name in a flow can ever be taken for one of its notes. Counters are named by their place, too.
python3 -I flowmap.py   tests `reach`"""
FAILS = {'failed', 'blocked', 'cannot'}; NO_AI = 'not_allowed'; NOBODY = ('nobody_left', 'nobody_free'); STOP = 'stopped'; SOFT = ('look', 'record'); CHANGE = 'change_wanted'
class Way:
    """one way from a place to the next one. `report`: (block, result) if the block ends on it; `wrote`: which counter each written piece of it counts"""
    __slots__ = ('src', 'dst', 'option', 'marks', 'counts', 'spent', 'resets', 'tests', 'sets', 'report', 'because', 'fresh', 'wrote')
    def __init__(w, **k):
        for f in w.__slots__: setattr(w, f, k.get(f, frozenset() if f in ('marks', 'counts', 'spent', 'resets', 'fresh') else () if f in ('tests', 'sets', 'wrote') else None))
    def on(w, **k): return Way(**{**{f: getattr(w, f) for f in w.__slots__}, **k})
def called(at):
    """a place in words"""
    if at[0] == '=': return f'end {at[2]}' + ('' if at[1] == 'flow' else f' of {at[1]}')
    return '/'.join('repair' if x == '!' else x for x in (at[1:] if at[0] == 'flow' else at)) or 'start'
def leaves(t): # every single way, whatever a test or a limit decides
    if not isinstance(t, dict): return [t]
    return ([t] if 'goto' in t or 'end' in t else []) + [x for k in ('then', 'else', 'outside') if k in t for x in leaves(t[k])]
class Map:
    def __init__(m, spec, keys_asking=lambda s: False):
        """`keys_asking(step)`: whether a question by level is always for the person"""
        m.spec = spec; m.parts = spec.get('parts', {}); m.ways = []; m.step = {}; m.block = {}; m.home = {}; m.calls = {}; m.locked = keys_asking; m.start = ('start',)
        m.blocks = {b['stage_id']: b for b in spec['stages']}; m.first_of = {b: m._first(m.blocks[b]['inside'], ('flow', b)) for b in m.blocks}; talk = spec['on_message']
        outer = {'m': spec, 'at': ('flow',), 'block': None, 'end': lambda w, o: m._add(w, ('=', 'flow', o))}
        m._add(Way(src=m.start), m.first_of[spec['stages'][0]['stage_id']])
        for i, b in enumerate(spec['stages']):
            def over(w, o, b=b, i=i): m._go(w.on(report=(b['stage_id'], o)), b['routes'][o], outer, i) # an ending of the inside goes on in the outer map
            m._walk(b['inside'], ('flow', b['stage_id']), over, b, over)
        if talk in m.parts: m._walk(m.parts[talk], ('message',), lambda w, o: m._add(w, ('=', 'message', o)), None, None)
        m.out = {}; m.into = {}
        for w in m.ways: m.out.setdefault(w.src, []).append(w); m.into.setdefault(w.dst, []).append(w)
        m.places = set(m.step) | {m.start} | {w.dst for w in m.ways}
    def _add(m, w, dst): m.ways.append(w.on(dst=dst))
    def _entry(m, s, at):
        here = (*at, s['stage_id']); return m._first(m.parts[s['part']], here) if 'part' in s and 'for_each' not in s else here
    def _first(m, inner, at): return m._entry(inner['stages'][0], at)
    def _fresh(m, inner, at): # the counters that begin at zero when a block is opened: all without `state`
        return {(at, n) for n, c in inner.get('loops', {}).items() if 'state' not in c}.union(*[m._fresh(m.parts[s['part']], (*at, s['stage_id'])) for s in inner['stages'] if 'part' in s])
    def _go(m, w, t, on, i):
        """follows one written way `t` of step i of the map `on`"""
        stages = on['m']['stages']; at = on['at']
        def put(n):
            s = stages[n]
            if on['block'] is None and on['at'] == ('flow',): m._add(w.on(fresh=frozenset(m._fresh(s['inside'], ('flow', s['stage_id'])))), m.first_of[s['stage_id']])
            else: m._add(w, m._entry(s, at))
        if t == 'next': put(i + 1); return
        if 'if' in t:
            m._go(w.on(tests=(*w.tests, (tuple(sorted(t['if'].items())), True))), t['then'], on, i); m._go(w.on(tests=(*w.tests, (tuple(sorted(t['if'].items())), False))), t['else'], on, i); return
        c = lambda l: ((*at, l.split('.')[0]), l.split('.')[1]) if '.' in l else (at, l)
        if 'loop' in t: m._go(w.on(spent=w.spent | {c(t['loop'])}), t['else'], on, i)
        if 'outside' in t: m._go(w.on(marks=w.marks | {'outside'}), t['outside'], on, i)
        w = w.on(counts=w.counts | ({c(t['loop'])} if 'loop' in t else set()), wrote=(*w.wrote, *([(c(t['loop']), id(t))] if 'loop' in t else [])), resets=w.resets | {c(l) for l in t.get('reset', [])}, sets=(*w.sets, *t.get('set', {}).items()), because=t.get('because', w.because))
        if 'end' in t: on['end'](w, t['end'])
        else: put(next(n for n, s in enumerate(stages) if s['stage_id'] == t['goto']))
    def _marks(m, s, o):
        k = s.get('kind'); f = set()
        if k == 'task': f |= {'fails'} if o in FAILS else {'no_ai'} if o == NO_AI else {'nobody'} if o in NOBODY and 'reviewer' in s else {'unknown'} if o == 'unknown' and 'actions' in s else {'success'}
        if k in ('do', 'action'): f |= {'unknown'} if o == 'unknown' else {'changed'} if o == s.get('changed', 'changed') else {('refused', a) for a in s['actions']} | {'refused', 'answer'} if k == 'do' and o == 'refused' else {'by_person', 'answer'} if k == 'do' and o == CHANGE else {'success'} if o == 'done' else set()
        if k == 'ask':
            level = s['who'] == 'by_level' and o != s['no'] and s.get('yes', o) == o # the one choice that a level can take by itself; every other one is the person's
            f |= {'answer'} if not level or m.locked(s) else set(); f |= {'by_person'} if s['who'] == 'by_level' and not level and o != s['no'] else set()
            f |= {'no'} if o == s.get('no') else {'handover'} if o == s.get('handover') else set(); f |= {'words'} if o in s.get('takes_words', {}) else set()
        if k == 'look': f |= {'progress'} if o == s.get('progress') else {'main'} if o == s.get('main_moved') else set()
        if k == 'next' and o == 'none': f |= {'none'}
        if k == 'news': f |= {('new', a) for a in s['for']} if o == 'go_on' else {'still_no', 'answer'}
        return frozenset(f)
    def _walk(m, inner, at, end, block, over, repairs=True):
        on = {'m': inner, 'at': at, 'block': block, 'end': end}; name = block['stage_id'] if block else None
        for i, s in enumerate(inner['stages']):
            me = (*at, s['stage_id'])
            if 'part' in s:
                m.calls[me] = s; m._walk(m.parts[s['part']], me, lambda w, o, s=s, i=i: m._go(w, s['routes'][o], on, i), block, over, repairs)
                if 'for_each' in s:
                    m.step[me] = s; m.block[me] = name; m.home[me] = at; m._add(Way(src=me), m._first(m.parts[s['part']], me)); m._go(Way(src=me, option=s['empty'], marks=frozenset({'empty'})), s['routes'][s['empty']], on, i)
                continue
            m.step[me] = s; m.block[me] = name; m.home[me] = at
            for o in s['options']:
                if o in s['routes']: m._go(Way(src=me, option=o, marks=m._marks(s, o)), s['routes'][o], on, i)
            if 'without_it' in s: m._go(Way(src=me, marks=frozenset({'by_person', 'answer', 'without_it'})), s['without_it'], on, i) # the person's button on the app's card for a step that failed
            talk = block['inside'].get('on_message') if block else None
            def message(w):
                t = talk['it_changes_the_work']; w = w.on(marks=w.marks | {'message', 'by_person', 'answer'})
                if isinstance(t, str): over(w, t)
                else: m._go(w, t, {'m': block['inside'], 'at': ('flow', name), 'block': block, 'end': over}, len(block['inside']['stages']))
            if isinstance(talk, dict): message(Way(src=me))
            p = s.get('on_failed', m.spec.get('on_failed')) if s.get('kind') in ('task', 'look', 'record') and repairs and block else None
            if p in m.parts:
                there = (*me, '!', p); m._add(Way(src=me, marks=frozenset({'broke_off'})), m._first(m.parts[p], there))
                def mended(w, o, me=me, s=s, i=i):
                    if o == 'again': m._add(w, me)
                    elif o == 'stop': m._add(w.on(report=(name, STOP)), ('=', 'flow', STOP))
                    elif o == NO_AI and NO_AI in s['routes']: m._go(w.on(marks=w.marks | {'no_ai'}), s['routes'][NO_AI], on, i)
                    elif o == 'it_changes_the_work' and isinstance(talk, dict): message(w.on(marks=w.marks | {'mended'}))
                m._walk(m.parts[p], there, mended, block, over, False)
    # --- the one question
    def reach(m, begin, through=None, over=None, message=False):
        """Every place that can be reached from `begin` (places, or ways). It goes on only from places that fit `through` and only on ways
        that fit `over`; the places it stops at are in the answer, too. So `x in reach([y], through=lambda p: p != z)` says whether x can be
        reached from y without passing z. The interruption by a message is left out unless it is asked for."""
        seen = set(); todo = []
        def come(p):
            if p in seen: return
            seen.add(p)
            if through is None or through(p): todo.append(p)
        def leave(p):
            for w in m.out.get(p, ()):
                if (message or 'message' not in w.marks) and (over is None or over(w)): come(w.dst)
        for b in begin: come(b.dst) if isinstance(b, Way) else leave(b)
        while todo: leave(todo.pop())
        return seen
    # --- what a place is
    def kind(m, p): return m.step.get(p, {}).get('kind') if p[0] != '=' else 'end'
    def soft(m, p): return m.kind(p) in SOFT # it only looks or writes down
    def person(m, p): return m.kind(p) == 'ask' and m.step[p]['who'] == 'person'
    def orchestrator(m, p): return m.kind(p) == 'ask' and m.step[p]['who'] == 'orchestrator'
    def acts(m, p): return m.kind(p) in ('do', 'action') or 'actions' in m.step.get(p, {}) # an action can begin here
    def asked_back(m, places): return [w for p in places for w in m.out.get(p, ()) if 'message' in w.marks] # a message that comes while one of these is open leaves it without its answer
    def that(m, *marks): return [w for w in m.ways if w.marks & set(marks)]
if __name__ == '__main__':
    import sys
    end = lambda o: {'end': o}; go = lambda n, **k: {'goto': n, **k}; step = lambda n, r, kind='look', **k: {'stage_id': n, 'kind': kind, 'options': list(r), 'routes': r, **k}
    part = {'stages': [step('p1', {'x': 'next'}), step('p2', {'x': end('out'), 'y': end('other')})]}
    f = {'on_message': 'beside', 'parts': {'p': part, 'fix': {'stages': [step('f1', {'x': end('again'), 'y': end('stop')})]}}, 'stages': [
        {'stage_id': 'a', 'options': ['ok', 'stopped'], 'routes': {'ok': {'if': {'field': 's', 'is': True}, 'then': go('b'), 'else': go('c', loop='n', **{'else': end('done')})}, 'stopped': end('stopped')}, 'inside': {'stages': [step('s1', {'x': 'next'}), {'stage_id': 'call', 'part': 'p', 'options': ['out', 'other'], 'routes': {'out': end('ok'), 'other': go('s1')}}]}},
        {'stage_id': 'b', 'options': ['ok', 'stopped'], 'routes': {'ok': 'next', 'stopped': end('stopped')}, 'inside': {'stages': [step('t', {'ok': end('ok')}, 'task', on_failed='fix')]}},
        {'stage_id': 'c', 'options': ['ok', 'stopped'], 'routes': {'ok': end('done'), 'stopped': end('stopped')}, 'inside': {'stages': [step('u', {'ok': end('ok')})]}}]}
    M = Map(f); A = lambda *x: ('flow', *x); done = ('=', 'flow', 'done'); wrong = 0
    def see(n, right): global wrong; wrong += not right; print('ok ' if right else 'BAD', n)
    see('through a part', A('a', 'call', 'p2') in M.reach([A('a', 's1')])); see('not without the part\'s first step', A('a', 'call', 'p2') not in M.reach([A('a', 's1')], through=lambda p: p != A('a', 'call', 'p1')))
    see('over the border of a block, by a test', A('b', 't') in M.reach([M.start])); see('by a limit', A('c', 'u') in M.reach([A('a', 's1')], through=lambda p: p != A('b', 't')))
    see('the end only by the used-up limit', done in M.reach([M.start], over=lambda w: w.src[1:2] == ('a',) or w.src == M.start) and done not in M.reach([M.start], over=lambda w: not w.spent and w.src[1:2] != ('c',)))
    see('into a repair and back', A('b', 't') in M.reach([A('b', 't', '!', 'fix', 'f1')])); see('a repair can stop the run', ('=', 'flow', 'stopped') in M.reach([A('b', 't')])); see('not when it is left out', ('=', 'flow', 'stopped') not in M.reach([A('b', 't')], over=lambda w: 'broke_off' not in w.marks))
    see('a place is not reached from itself without a circle', A('b', 't') not in M.reach([A('b', 't')], over=lambda w: 'broke_off' not in w.marks)); see('and is with one', A('a', 's1') in M.reach([A('a', 's1')]))
    see('the places it stops at are in the answer', A('a', 'call', 'p1') in M.reach([A('a', 's1')], through=lambda p: False)); see('from one way only', M.reach([w for w in M.ways if w.src == A('c', 'u')]) == {done})
    f['stages'][0]['inside']['on_message'] = {'it_changes_the_work': 'ok'}; N = Map(f); see('a message can come at every step, and is left out unless asked for', A('c', 'u') in N.reach([A('a', 's1')], through=lambda p: False, message=True) and A('c', 'u') not in N.reach([A('a', 's1')], through=lambda p: False))
    sys.exit(bool(wrong))

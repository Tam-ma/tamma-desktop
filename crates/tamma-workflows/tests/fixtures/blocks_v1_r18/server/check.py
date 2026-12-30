#!/usr/bin/env python3
"""Reference checker of the form blocks.v1, version 4.0. Three passes; each one starts only if the one before found nothing:
1. `shape.py`: which fields, of which type, at which kind of step.   2. `names`: everything that is named exists and fits.
3. `rules`: every rule about ways, on one map of the whole flow (`flowmap.py`).
python3 -I check.py                     all shared examples: valid/ must pass, each file of invalid/ and cases/ must give exactly its codes
python3 -I check.py [--piece N] file... these flows; with a piece: what comes later is `not_built_yet`"""
import glob, json, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from shape import shape, whole, fits, why_refused, keys, tools, DEEP, ACTIONS, LISTS, KEYS, WORK, FACTS, PLACES, TOOLS, WAITS, UUID, NAME, VERSION
from flowmap import Map, Way, leaves, called, FAILS, NO_AI, NOBODY, STOP, CHANGE
TRIES = 10_000 # so many ways the results of one block may go together before the checker gives up
MOST = 3000 # so many places the map of a flow may have, with every part and every repair opened where it is used
DONE = ['not_done', 'done', 'unknown']; ENDS = {'done', 'refused', 'check_failed', 'changed', 'unknown'}; TALK = {'go_on', 'it_changes_the_work', 'stop'}; MEND = {'again', 'stop'}; MEND_TOO = {'it_changes_the_work', NO_AI}
LEVEL = {'always_asks', 'only_the_person_changes_it', 'level'}; ABOUT_A_MESSAGE = re.compile(r'(?:^|(?<!commit)_)messages?(?:_|\Z)') # the word is reserved for what the app does itself
def used_parts(spec, m):
    got = set(); todo = [m]
    while todo:
        more = {s['part'] for s in todo.pop()['stages'] if s.get('part') in spec.get('parts', {})} - got; got |= more; todo += [spec['parts'][p] for p in more]
    return got
def writes(s): return s.get('kind') == 'task' and 'check' not in s and any(TOOLS[t].get('writes') for t in WORK.get(s['work'], {'tools': ()})['tools']) # a step that makes work
def broken_off(spec, s): return s.get('on_failed', spec.get('on_failed')) if s.get('kind') in ('task', 'look', 'record') else None # the part that repairs it
def places(spec):
    """(how many places the map gets with every part opened where it is called, how deep parts call parts); no part may contain itself. The part that reads a message and a repair count like a part that is called"""
    parts = spec.get('parts', {}); size = {}; talk = spec['on_message']
    def sum_(m, repairs): return sum(1 + (size[s['part'], repairs][0] if s.get('part') in parts else 0) + (size[r, False][0] if repairs and (r := broken_off(spec, s)) in parts else 0) for s in m['stages']), 1 + max([size[s['part'], repairs][1] for s in m['stages'] if s.get('part') in parts] + [size[r, False][1] for s in m['stages'] if repairs and (r := broken_off(spec, s)) in parts], default=0)
    for repairs in (False, True):
        for n in parts:
            todo = [n]
            while todo:
                need = [s['part'] for s in parts[todo[-1]]['stages'] if s.get('part') in parts and (s['part'], repairs) not in size]
                if need: todo.append(need[0])
                else: n = todo.pop(); size[n, repairs] = sum_(parts[n], repairs)
    all_ = [sum_(b['inside'], True) for b in spec['stages']] + ([(size[talk, False][0], 1 + size[talk, False][1])] if talk in parts else []); return sum(x for x, _ in all_), max(y for _, y in all_)
def menders(spec): # the parts that repair a step that broke off
    maps = [b['inside'] for b in spec['stages']] + list(spec.get('parts', {}).values())
    return ({spec.get('on_failed')} | {s['on_failed'] for m in maps for s in m['stages'] if 'on_failed' in s}) - {None, 'none'}
def starts_a_run(s): return any(ACTIONS.get(a, {}).get('starts_a_run') for a in s.get('actions', [])) or any(ACTIONS[a].get('starts_a_run') and set(keys(s)) & set(ACTIONS[a]['action_keys']) for a in ACTIONS) and s.get('kind') == 'action'
def endings(m): return {w['end'] for s in m['stages'] for r in [*s['routes'].values(), *([s['without_it']] if 'without_it' in s else [])] for w in leaves(r) if isinstance(w, dict) and 'end' in w}
def splits(known, name, v, least):
    """what is known about a field, parted by one test: (where the test holds, where it doesn't); None where no value is left"""
    d = known[name]
    if d['type'] == 'number':
        lo, hi, out = v or (d['min'], d['max'], frozenset())
        def left(lo, hi, out):
            while lo in out: lo += 1
            while hi in out: hi -= 1
            return (lo, hi, out) if lo <= hi else None
        if least[0]: return left(max(lo, least[1]), hi, out), left(lo, min(hi, least[1] - 1), out)
        x = least[1]; return ((x, x, frozenset()) if lo <= x <= hi and x not in out else None), left(lo, hi, out | {x})
    all_ = v or frozenset((False, True) if d['type'] == 'bool' else d['values']); x = frozenset([least[1]]); return all_ & x or None, all_ - x or None
def together(two, places, known, full):
    """every way these two results can go at the same moment: with one value for each field and one state for each counter, never a pair that can't happen. Yields whether they lead to different places. `full`: counters whose limit is 0, so they are always used up"""
    todo = [(*two, {}, dict.fromkeys(full, True))]
    while todo:
        one, other, values, used = todo.pop()
        for t, back in ((one, lambda x: (x, other)), (other, lambda x: (one, x))):
            if type(t) is dict and 'if' in t:
                c = t['if']; f = c['field']
                for v, y in zip(splits(known, f, values.get(f), ('at_least' in c, c.get('is', c.get('at_least')))), ('then', 'else')):
                    if v: todo.append((*back(t[y]), {**values, f: v}, used))
                break
            if type(t) is dict and 'loop' in t and not (t['loop'] in used and not used[t['loop']]):
                l = t['loop']
                if l not in used: todo.append((one, other, values, {**used, l: False}))
                todo.append((*back(t['else']), values, {**used, l: True})); break
        else: yield places(one) != places(other)
def used_up(spec, loops): return {n for n, c in loops.items() if spec.get('settings', {}).get(c['max'].get('setting'), {}).get('default') == 0} # a counter whose limit in the file is 0. An outer one is used up from the beginning; an inner one can get more from the person
def locked(s): return any(KEYS.get(k, {}).get('always_asks') is True for k in keys(s)) # the person is asked at every level
def every(t): return [] if not isinstance(t, dict) else [t] + [x for y in ('then', 'else', 'outside') if y in t for x in every(t[y])]
def tests(t): return [] if not isinstance(t, dict) else ([t['if']] if 'if' in t else []) + [x for k in ('then', 'else', 'outside') if k in t for x in tests(t[k])]
# ---------------------------------------------------------------- 2. names
def names(spec):
    bad = []; no = lambda code, where: bad.append((code, where)); settings = spec.get('settings', {}); inputs = spec.get('inputs', {}); parts = spec.get('parts', {}); texts = spec.get('texts', {}); talk = spec['on_message']; blocks = spec['stages']; outer = [b['stage_id'] for b in blocks]; mends = menders(spec)
    known = {}; owner = {}; reads = {b: set() for b in outer}; assigned = set(); used_settings = set(); asked = {}; worded = {}; lined = {}; outcomes = set(spec['outcomes'])
    with_own = lambda p: {p} | used_parts(spec, parts[p]) if p in parts else set()
    # the flow itself
    if STOP not in outcomes or any(b['routes'].get(STOP) != {'end': STOP} for b in blocks): no('no_stopped', 'flow: `stopped` is an outcome and a result of every block, and only ends the run')
    for x in sorted({'cancelled'} & (outcomes | {o for b in blocks for o in b['options']})): no('bad_name', f'{x}: the server\'s own word for a run that was ended')
    if set(spec['says_done']) - outcomes or STOP in spec['says_done']: no('bad_says_done', 'flow')
    for b in blocks:
        for o, t in b['routes'].items():
            if o != STOP and all(isinstance(x, dict) and x.get('end') == STOP for x in leaves(t)): no('one_word_for_an_end', f"{b['stage_id']}.{o}")
    if len(blocks) == 1:
        for o, t in blocks[0]['routes'].items():
            if not isinstance(t, dict) or set(t) != {'end'}: no('one_block_must_end', f'{outer[0]}.{o}')
        if inputs or blocks[0]['state']: no('one_block_has_no_state', outer[0])
    for x in sorted((set(KEYS) | LEVEL) & {*settings, *inputs}): no('level_is_the_persons', x)
    calls = {n: {s['part'] for s in p['stages'] if 'part' in s} for n, p in parts.items()}
    for m in [b['inside'] for b in blocks] + list(parts.values()):
        for s in m['stages']:
            if 'part' in s and s['part'] not in parts: no('no_such_part', s['stage_id'])
            elif 'part' in s and s['part'] == talk: no('message_is_an_interruption', s['stage_id'])
            elif 'part' in s and s['part'] in mends: no('bad_on_failed', s['stage_id'])
    def inside_of(n): # every part n calls, over other parts
        seen, todo = set(), list(calls.get(n, ()))
        while todo:
            x = todo.pop()
            if x not in seen: seen.add(x); todo += calls.get(x, ())
        return seen
    for n in parts:
        if n in inside_of(n): no('part_contains_itself', n)
    if any(c == 'part_contains_itself' for c, _ in bad): return bad
    if (much := places(spec))[0] > MOST or much[1] > DEEP: return [*bad, ('too_big', f'flow: {much[0]} places, parts {much[1]} deep')]
    called_ones = set().union(*[used_parts(spec, b['inside']) for b in blocks], with_own(talk), *[with_own(p) for p in mends])
    for n in sorted(set(parts) - called_ones): no('part_not_used', n)
    for n in sorted({'beside', 'none'} & set(parts)): no('bad_name', f'part {n}: the word is taken')
    if talk != 'beside' and talk not in parts: no('no_such_part', 'on_message')
    elif talk != 'beside' and endings(parts[talk]) != TALK: no('bad_message_part', talk)
    for p in sorted(mends):
        if p not in parts: no('no_such_part', f'on_failed: {p}')
        elif p == talk or not MEND <= endings(parts[p]) <= MEND | MEND_TOO: no('bad_repair_part', p)
    # fields and inputs
    for n, d in inputs.items(): known[n] = d
    for b in blocks:
        may = {a for m in [b['inside'], *[parts[p] for p in used_parts(spec, b['inside'])]] for s in m['stages'] for a in s.get('actions', [])}
        for n, d in b['state'].items():
            w = f"{b['stage_id']}.{n}"
            if n in known: no('declared_twice', w)
            known[n] = d; owner[n] = b['stage_id']
            if 'action' in d: # the app fills it from its own record of the action, in every report of this block
                if d['type'] != 'word' or d['values'] != DONE or d['default'] != 'not_done': no('bad_action_field', w)
                elif d['action'] not in may: no('action_not_used', f"{w}: {d['action']}")
                else: assigned.add(n)
    counted_by = {}
    def limits(m, where, block, lists):
        for n, c in m.get('loops', {}).items():
            x = c['max']; at = f'{where}/{n}'; s = settings.get(x.get('setting'))
            if 'list' in x:
                if x['list'] not in LISTS or 'state' in c or x['list'] not in lists: no('limit_not_a_setting', at)
                continue
            used_settings.add(x['setting'])
            if s is None or not whole(s['default']): no('limit_not_a_setting', at); continue
            if 'state' in c:
                f = c['state']; assigned.add(f)
                if block is None or owner.get(f) != block or known[f]['type'] != 'number' or known[f]['min'] != 0 or known[f]['default'] != 0 or counted_by.get(f, at) != at: no('count_not_declared', f'{at}: {f}') # one field for one counter, and it has to begin at 0
                # Reported is at most the field's max. With a higher limit the counter would never reach it after a new start.
                elif 'max' not in s or s['max'] > known[f]['max']: no('limit_above_count', f'{at}: {f}')
                else: reads[block].add(f); counted_by[f] = at
    def a_test(c, where, block, inner, s):
        if 'any' in c:
            if 'lines' not in s: no('bad_test', where)
        elif 'setting' in c:
            x = settings.get(c['setting'], {}); used_settings.add(c['setting'])
            if x.get('type') != 'word' or c['is'] not in x['values']: no('bad_test', where)
        else:
            d = known.get(c['field'])
            if d is None or block is None: no('no_such_field', f"{where}: {c['field']}"); return
            if 'is' in c and not fits(d, c['is']) or 'at_least' in c and not (d['type'] == 'number' and fits(d, c['at_least'])): no('bad_test', where)
            reads[block].add(c['field'])
    def a_way(r, where, m, i, ends, block, inner, s, k, part, talking=False):
        """one written way: does all that it names exist?"""
        ids = [x['stage_id'] for x in m['stages']]; loops = m.get('loops', {})
        for c in tests(r): a_test(c, where, block, inner, s)
        for t in leaves(r):
            if t == 'next' and i + 1 >= len(ids): no('nothing_next', where)
        for t in every(r):
            if 'goto' in t and t['goto'] not in ids: no('no_such_step', f"{where}: {t['goto']}")
            if 'end' in t:
                if t['end'] not in ends: no('no_such_ending', f"{where}: {t['end']}")
                if 'loop' in t and not part and '.' not in t['loop'] and 'state' not in loops.get(t['loop'], {}): no('count_never_used', f"{where}: {t['loop']}") # counted and then left: only a count that is still there the next time makes sense
                if inner and not talking and ABOUT_A_MESSAGE.search(t.get('because', '')): no('message_is_an_interruption', where)
                if inner and not part and t['end'] == STOP and 'set' in t: no('stopped_carries_state', where)
            for l in [*([t['loop']] if 'loop' in t else []), *t.get('reset', [])]:
                call, _, own = l.partition('.'); at = next((parts.get(x.get('part'), {}).get('loops', {}) for x in m['stages'] if x['stage_id'] == call), {}) if own else loops
                if (own or l) not in at: no('no_such_loop', f'{where}: {l}')
                elif k == 'ask' and 'state' in at[own or l]: no('state_from_a_question', f'{where}: {l}')
            for f, v in t.get('set', {}).items():
                d = known.get(f)
                if owner.get(f) != block or block is None: no('not_its_field', f'{where}: {f}'); continue
                assigned.add(f)
                if 'action' in d: no('app_fills_this', f'{where}: {f}')
                if f in counters_of_fields: no('count_set_by_hand', f'{where}: {f}')
                if k == 'ask': no('state_from_a_question', f'{where}: {f}')
                if k == 'do': no('state_from_a_reason', f'{where}: {f}')
                if isinstance(v, dict):
                    if 'run' in v: right = d['type'] == 'id' and starts_a_run(next((x for x in m['stages'] if x['stage_id'] == v['run']), {}))
                    elif 'count' in v: right = d['type'] == 'number' and next((x for x in m['stages'] if x['stage_id'] == v['count']), {}).get('kind') in ('task', 'record', 'look')
                    else: q = inputs.get(v['input']); reads[block].add(v['input']); right = q is not None and q['type'] == d['type'] and (d['type'] == 'bool' or d['type'] == 'number' and d['min'] <= q['min'] and q['max'] <= d['max'] or d['type'] == 'word' and set(q['values']) <= set(d['values']))
                    if not right: no('bad_value', f'{where}: {f}')
                elif d['type'] == 'id' or not fits(d, v): no('bad_value', f'{where}: {f}')
    counters_of_fields = {c['state'] for m in [b['inside'] for b in blocks] + list(parts.values()) for c in m.get('loops', {}).values() if 'state' in c}
    makers = {b['stage_id'] for b in blocks if any(s.get('kind') == 'task' for m in [b['inside'], *[parts[p] for p in used_parts(spec, b['inside'])]] for s in m['stages'])}
    def step(s, i, m, where, block, part, talking, ends):
        w = f"{where}/{s['stage_id']}"; k = s.get('kind', 'part'); o = s['options']; ids = {x['stage_id']: x for x in m['stages']}; routes = [(f'{w}.{x}', r) for x, r in s['routes'].items()] + ([(f'{w}.without_it', s['without_it'])] if 'without_it' in s else [])
        for x, r in routes: a_way(r, x, m, i, ends, block, True, s, k, part, talking)
        if not talking and [x for x in o if ABOUT_A_MESSAGE.search(x)]: no('message_is_an_interruption', w)
        if talking and s.get('on_failed', 'none') != 'none' or part in mended and s.get('on_failed', 'none') != 'none': no('bad_on_failed', w) # neither is repaired by a part: there the app asks with its own card
        for a in [*s.get('actions', []), *s.get('for', []), *[a for v in s.get('opens', {}).values() for a in v]]:
            if a not in ACTIONS: no('no_such_action', f'{w}: {a}')
        for t in tools(s):
            if t not in TOOLS: no('no_such_tool', f'{w}: {t}')
            elif k == 'look' and not TOOLS[t].get('reads'): no('look_changes_something', f'{w}: {t}')
        for x in s.get('reads', []) if 'progress' not in s else (): # the same map first, then the insides of the blocks; `block/step` says which one
            if x in ids: continue
            found = [1 for b in blocks for y in b['inside']['stages'] if x in (y['stage_id'], f"{b['stage_id']}/{y['stage_id']}")]
            if len(found) != 1: no('unclear_step' if found else 'no_such_step', f'{w}: {x}')
        for f in s.get('reads_state', []):
            if f not in known or block is None: no('no_such_field', f'{w}: {f}')
            else: reads[block].add(f)
        if 'without_it' in s and ('failed' in s['routes'] or any(isinstance(t, dict) and (t.get('end') == STOP or t.get('goto') == s['stage_id']) for t in leaves(s['without_it']))): no('bad_without_it', w) # "End the run" and "Try again" are on the card already
        if k == 'task':
            if NO_AI not in o or 'denied' in o: no('no_way_when_not_allowed', w)
            if s['work'] not in WORK or s['work'] == 'read_message' and not talking: no('bad_work', w) # a message is read only by the part for it
            else:
                for x in [t for t in tools(s) if t in TOOLS and t not in WORK[s['work']]['tools']] + [a for a in s.get('actions', []) if a in ACTIONS and a not in WORK[s['work']]['actions']]: no('too_much_for_the_work', f'{w}: {x}')
                if s['work'] == 'review' and 'check' not in s: no('bad_check', w)
                if writes(s) and 'partly' not in s or 'partly' in s and ('check' in s or set(s['partly']) - set(o) or set(s['partly']) & {*FAILS, NO_AI, *NOBODY, 'unknown'}): no('whole_or_part', w)
        if 'check' in s and (not {s['check']['good'], s['check']['not_good']} <= set(o) or s['check']['good'] == s['check']['not_good'] or {s['check']['good'], s['check']['not_good']} & {*FAILS, NO_AI, *NOBODY, 'unknown'}): no('bad_check', w)
        if 'actions' in s or k == 'action':
            if 'unknown' not in o: no('action_needs_unknown', w)
        if k == 'do' and (ENDS - set(o) or set(o) - (ENDS | {CHANGE}).union(*[ACTIONS[a]['reasons'] for a in s['actions'] if a in ACTIONS])): no('results_of_the_action', w)
        if k == 'action' and (s['changed'] not in o or s['changed'] == 'unknown'): no('action_needs_changed', w)
        if k == 'next':
            if s['list'] not in LISTS or set(o) != {'one', 'none'}: no('bad_list', w)
            if 'from' in s and ids.get(s['from'], {}).get('lines', {}).get('list') != s['list']: no('bad_lines', w)
        if k == 'news' and set(o) != {'go_on', 'still_no'}: no('bad_news', w)
        if 'of' in s and s['of'] not in LISTS: no('bad_list', w)
        if 'waits_for' in s and s['waits_for'] not in WAITS: no('no_such_wait', w)
        if 'progress' in s or 'main_moved' in s:
            marked = [s[x] for x in ('progress', 'main_moved') if x in s]
            if 'progress' not in s or set(marked) - set(o) or len(set(marked)) != len(marked) or len(o) <= len(marked) or 'reads' not in s or any(x == s['stage_id'] or x not in {*ids, *outer} for x in s['reads']): no('bad_progress', w)
        if 'reviewer' in s:
            v = s['reviewer']; maps = [m] + ([b['inside'] for b in blocks if b['stage_id'] == block]); near = {x['stage_id']: x for y in maps for x in y['stages']}
            makes = lambda x: x in makers or x in near and (near[x].get('kind') == 'task' or 'part' in near[x] and any(y.get('kind') == 'task' for p in with_own(near[x]['part']) for y in parts[p]['stages']))
            if any(x == s['stage_id'] or x == block or part and near.get(x, {}).get('part') in parts and part in with_own(near[x]['part']) for x in v['not_the_author_of']): no('checks_itself', w)
            elif not all(makes(x) for x in v['not_the_author_of']) or v.get('not_answered_in', next(iter(LISTS))) not in LISTS or set(NOBODY) - set(o): no('bad_reviewer', w)
        elif k == 'task' and set(NOBODY) & set(o): no('bad_reviewer', w)
        if 'needs' in s and any(x == s['stage_id'] or 'check' not in ids.get(x, {}) or ids[x]['check']['good'] != g for x, g in s['needs'].items()): no('bad_needs', w)
        if k == 'ask':
            q = s['question']; asked.setdefault(q, []).append(set(o)); worded.setdefault(q, set()).update(s.get('takes_words', {})); lined.setdefault(q, set()).update(s.get('lines', {}).get('words', {}).values()); n = s.get('no')
            if n is not None and (n not in o or len(o) < 2): no('no_way_for_no', w)
            if set(s.get('takes_words', {})) - set(o): no('bad_words', w)
            if s['who'] == 'by_level' and (s.get('yes', n) not in o or (s['yes'] == n if 'yes' in s else len(o) > 2)): no('bad_yes', w)
            if s['who'] == 'orchestrator':
                if s['handover'] not in o: no('no_way_to_the_person', w)
                if set(s['means']) != set(o) - {s['handover']}: no('choice_without_meaning', w)
            if 'opens' in s and set(s['opens']) - (set(o) - {n}): no('bad_opens', w)
            if 'entry_of' in s and ids.get(s['entry_of'], {}).get('kind') not in ('task', 'record', 'look'): no('bad_entry', w)
            if 'lines' in s:
                l = s['lines']
                if l['list'] not in LISTS or len(set(l['words'].values())) != 3 or l.get('action', next(iter(ACTIONS))) not in ACTIONS or keys(s) and 'action' in l: no('bad_lines', w)
        if 'part' in s and s['part'] in parts:
            e = endings(parts[s['part']]); each = 'for_each' in s
            if set(o) != e | ({s['empty']} if each else set()): no('part_endings_differ', w)
            if each:
                f = s['for_each']
                if set(s['join']) != e: no('join_incomplete', w)
                if 'setting' in f: used_settings.add(f['setting'])
                if 'setting' in f and type(settings.get(f['setting'], {}).get('default')) is not list or 'result' in f and (f['result'] == s['stage_id'] or f['result'] not in {*ids, *outer}): no('no_such_list', w)
    def walk(m, where, block, part, talking=False, ends=None):
        limits(m, where, block, {s.get('list') for s in m['stages']}); reasons = {}
        for i, s in enumerate(m['stages']):
            step(s, i, m, where, block, part, talking, ends)
            for r in [*s['routes'].values(), *([s['without_it']] if 'without_it' in s else [])]:
                for t in leaves(r):
                    if isinstance(t, dict) and 'end' in t: reasons.setdefault(t['end'], []).append((t.get('because') or 'part' in s, s['stage_id']))
        for e, r in reasons.items(): # several ways to one result: each says which it was. After a part its own reason stays.
            if len(r) > 1: [no('reason_missing', f'{where}/{x}') for because, x in r if not because]
    mended = set().union(*[with_own(p) for p in mends]) if mends else set()
    limits(spec, 'flow', None, set())
    for i, b in enumerate(blocks):
        n = b['stage_id']; t = b['inside'].get('on_message')
        if ABOUT_A_MESSAGE.search(n) or [o for o in b['options'] if ABOUT_A_MESSAGE.search(o)]: no('message_is_an_interruption', n)
        for o, r in b['routes'].items():
            a_way(r, f'flow/{n}.{o}', spec, i, outcomes, n, False, b, None, None)
        walk(b['inside'], n, n, None, ends=set(b['options']))
        for p in sorted(used_parts(spec, b['inside']) - {talk}): walk(parts[p], f'{n}/part {p}', n, p, ends=endings(parts[p]))
        if talk == 'beside':
            if t not in (None, 'beside'): no('bad_on_message', n)
        elif t is None or isinstance(t, dict) and isinstance(t['it_changes_the_work'], str) and t['it_changes_the_work'] not in b['options']: no('message_leads_nowhere', n)
        elif isinstance(t, dict) and isinstance(t['it_changes_the_work'], dict):
            r = t['it_changes_the_work']
            if any(not isinstance(x, dict) or 'goto' not in x for x in leaves(r)) or tests(r) or 'loop' in r or 'set' in r: no('message_leads_nowhere', n)
            else: a_way(r, f'{n}.on_message', b['inside'], len(b['inside']['stages']), set(), n, True, {}, 'ask', None)
    for p in sorted(with_own(talk)): walk(parts[p], f'on_message/part {p}', None, p, True, endings(parts[p]))
    for p in sorted(mended): walk(parts[p], f'on_failed/part {p}', None, p, False, endings(parts[p]))
    for p in sorted(mends & set(parts)):
        if 'it_changes_the_work' in endings(parts[p]):
            for b in blocks: # the block has to say what comes next then
                if not isinstance(b['inside'].get('on_message'), dict) and any(s.get('kind') in ('task', 'look', 'record') and s.get('on_failed', spec.get('on_failed')) == p for m in [b['inside'], *[parts[x] for x in used_parts(spec, b['inside'])]] for s in m['stages']): no('repair_leads_nowhere', f"{p}: {b['stage_id']}")
    # texts and settings
    for q, sets in asked.items():
        t = texts.get(q, {}); o = set().union(*sets)
        if set(t.get('options', {})) != o or set(t.get('words', {})) != worded[q] or set(t.get('lines', {})) != lined[q]: no('text_missing', q)
        for x in sorted({x for v in [t.get('text', ''), t.get('more', ''), *t.get('sections', []), *[y for k in ('options', 'words', 'lines') for y in t.get(k, {}).values()]] for x in re.findall(r'\{([^{}]*)\}', v)} - set(PLACES)): no('unknown_place', f'text {q}: {x}')
    for q in sorted(set(texts) - set(asked)): no('text_not_used', q)
    for n in sorted(set(settings) - used_settings): no('setting_not_used', n)
    follows = {b['stage_id']: {t['goto'] if isinstance(t, dict) else outer[i + 1] for r in b['routes'].values() for t in leaves(r) if isinstance(t, dict) and 'goto' in t or t == 'next' and i + 1 < len(outer)} for i, b in enumerate(blocks)}
    def after(b):
        seen, todo = set(), list(follows[b])
        while todo:
            x = todo.pop()
            if x not in seen and x in follows: seen.add(x); todo += follows[x]
        return seen
    for n, d in known.items():
        really = {b for b, r in reads.items() if n in r}
        if set(d['used_by']) != really: no('use_differs', f"{n}: file {sorted(d['used_by'])}, map {sorted(really)}")
        if n in owner and n not in assigned: no('never_set', n)
        if n in owner and really - after(owner[n]) - {owner[n]}: no('user_never_comes_later', n)
    return bad
# ---------------------------------------------------------------- 3. the drawing
# These rules help the one who draws. They prove nothing about a run: what may happen, the app decides from its own record in the moment it happens (CONTRACT.md, chapter 1).
def rules(spec):
    M = Map(spec, locked); bad = set(); no = lambda code, where: bad.add((code, where)); say = lambda w: f'{called(w.src)}{"." + w.option if w.option else ""}'; talk = spec['on_message']
    # every step can be reached, every result is given
    there = M.reach([M.start], message=True)
    if talk != 'beside': there |= M.reach([Way(dst=M._first(M.parts[talk], ('message',)))])
    seen = {id(M.step[q]) for q in there if q in M.step} | {id(s) for p, s in M.calls.items() if any(q[:len(p)] == p for q in there)}
    for p, s in [*M.step.items(), *M.calls.items(), *[(('flow', f'part {n}', s['stage_id']), s) for n, m in M.parts.items() for s in m['stages'] if not any(s is x for x in [*M.step.values(), *M.calls.values()])]]:
        if id(s) not in seen: no('never_reached', called(p))
    given = {w.report for w in M.ways if w.report}
    for b in spec['stages']:
        for o in b['options']:
            if o != STOP and (b['stage_id'], o) not in given: no('option_never_given', f"{b['stage_id']}: {o}")
    # a count has to be there the next time
    kept = {}
    for w in M.ways:
        for c, t in w.wrote: # a part can be called in several places: it is enough if the count is used in one of them
            lost = w.report[1] == STOP or 'state' not in _loops(M, c[0])[c[1]] if w.report and len(c[0]) > 1 else c[0] == ('flow',) and w.dst[0] == '='
            kept.setdefault(t, []).append((lost, f'{say(w)}: {c[1]}'))
    for x in kept.values():
        if all(lost for lost, _ in x): no('count_never_used', x[0][1])
    for w in M.ways: # an end without a result carries nothing, also if a part set it
        if w.report and w.report[1] == STOP and w.sets: no('stopped_carries_state', say(w))
    # a value comes from a step that is over
    for p, s in M.step.items():
        for t, broke in [(t, r is s.get('without_it')) for r in [*s['routes'].values(), s.get('without_it')] for t in every(r)]: # after `without_it` the step itself gave nothing
            for f, v in t.get('set', {}).items():
                x = next((v[k] for k in ('run', 'count') if isinstance(v, dict) and k in v), None)
                if x is not None and (x == p[-1] and broke or x != p[-1] and p in M.reach([Way(dst=M.first_of[M.block[p]])], through=lambda q, a=(*M.home[p], x): q[:len(a)] != a)): no('bad_value', f'{called(p)}: {f}, before {x} is over')
    # a message shown beside the run, and the part that reads one: no action
    for p in M.step:
        b = M.block[p]
        if M.acts(p) and b and (talk == 'beside' or M.blocks[b]['inside'].get('on_message') == 'beside'): no('bad_on_message', f'{called(p)}: beside, with an action')
        if p[0] == 'message' and (M.acts(p) or M.step[p].get('list', 'message_parts') != 'message_parts'): no('bad_message_part', called(p))
    return sorted(bad | circles(M) | direct(spec))
def twice(spec):
    """two results of a block are two only if something else can follow. It follows both ways together, until one moment is found where they lead to different places"""
    ids = [b['stage_id'] for b in spec['stages']]; bad = set(); known = {**spec.get('inputs', {}), **{n: d for b in spec['stages'] for n, d in b['state'].items()}}
    full = used_up(spec, spec.get('loops', {}))
    for i, b in enumerate(spec['stages']):
        place = lambda t: ids[i + 1] if t == 'next' else t['goto'] if 'goto' in t else ('end', t['end']); plain = {}; tested = []; tries = 0
        for o in b['options']: # their order, so that the order of the names in the file changes nothing
            t = b['routes'][o]
            if type(t) is dict and ('if' in t or 'loop' in t): tested.append(o)
            else: plain.setdefault(place(t), []).append(o)
        bad |= {('same_way_twice', f"{b['stage_id']}: {', '.join(x)}") for x in plain.values() if len(x) > 1}
        for o, p in [(o, p) for n, o in enumerate(tested) for p in [*tested[:n], *[x[0] for x in plain.values()]]]:
            for differ in together((b['routes'][o], b['routes'][p]), place, known, full):
                tries += 1
                if differ or tries > TRIES: break
            if tries > TRIES: bad.add(('too_many_ways', f"{b['stage_id']}: its results can go in more than {TRIES} ways together, so nobody can see whether they lead to different places")); break
            if not differ: bad.add(('same_way_twice', f"{b['stage_id']}: {o}, {p}"))
    return bad
def boxes(spec):
    """PIECE 1, what the server may see, by form alone: a box in which an answer or words can change the result has one result besides `stopped`, no field, no count, and the run never comes back to it. Every box after it has one result and no field either. For later pieces this is open (CONTRACT.md, chapter 3)."""
    ids = [b['stage_id'] for b in spec['stages']]; bad = set()
    to = {b['stage_id']: {t['goto'] if isinstance(t, dict) else ids[i + 1] for r in b['routes'].values() for t in leaves(r) if isinstance(t, dict) and 'goto' in t or t == 'next' and i + 1 < len(ids)} for i, b in enumerate(spec['stages'])}
    def after(n):
        seen, todo = set(), list(to[n])
        while todo:
            x = todo.pop()
            if x not in seen: seen.add(x); todo += to[x]
        return seen
    asking = []; plain = {}
    for b in spec['stages']:
        n = b['stage_id']; results = [o for o in b['options'] if o != STOP]; why = []; shows = [f'{len(results)} results'] if len(results) != 1 else []
        if b['state']: shows.append('a field')
        plain[n] = list(shows)
        if any('loop' in t for r in b['routes'].values() for t in every(r)): shows.append('a count')
        if n in after(n): shows.append('the run comes back to it')
        for s in b['inside']['stages']:
            if s.get('kind') == 'ask': why.append(s['stage_id'])
            if 'without_it' in s: why.append(f"{s['stage_id']}: without_it")
            if s.get('work') == 'read_message': why.append(f"{s['stage_id']}: reads what the person wrote")
            if s.get('partly'): why.append(f"{s['stage_id']}: the person can take a part")
            if s.get('kind') == 'task' and 'check' in s: why.append(f"{s['stage_id']}: the person can check it")
            if s.get('kind') == 'task' and any(t != {'end': STOP} for t in [{k: v for k, v in t.items() if k == 'end'} if isinstance(t, dict) else t for t in leaves(s['routes'][NO_AI])]): why.append(f"{s['stage_id']}.{NO_AI}")
        if shows and why: bad.add(('box_that_asks', f"{n}: {', '.join(shows)}, and an answer can change the result at {', '.join(why)}"))
        if why: asking.append(n)
        for s in b['inside']['stages']: # a check judges the work, so it never changes it
            if s.get('kind') == 'task' and 'check' in s and (any(TOOLS[t].get('writes') for t in tools(s)) or any(TOOLS[t].get('writes') for t in WORK[s['work']]['tools'])): bad.add(('check_that_writes', f"{n}/{s['stage_id']}"))
    for n in asking: # what comes after a question can show what was answered there
        for x in after(n):
            if plain[x]: bad.add(('box_that_asks', f"{x}: {', '.join(plain[x])}, and it can come after the question in {n}"))
    return bad
def surely(stages, ids, i, s, o, zero):
    """does this choice go back or go on, as long as its counter has tries left? None: that can't be told from the drawing, so the app decides. Sure is only the question itself (neither), a step in its `reads` that makes work, and an end: the order in the file says nothing about what has run. `zero`: counters whose limit in the file is 0: the person can change it, so nobody can tell"""
    t = s['routes'][o]; j = i; been = set()
    while True:
        if type(t) is dict and ('if' in t or 'loop' in t and (been or t['loop'] in zero)): return None
        if type(t) is dict and 'end' in t: return 'goes_on'
        j = j + 1 if t == 'next' else ids.index(t['goto']); y = stages[j]
        if j == i: return 'neither'
        if y.get('kind') == 'task' and 'check' not in y and y.get('work') != 'review' and y['stage_id'] in s.get('reads', ()): return 'goes_back'
        if y.get('kind') not in ('look', 'record') or len(y['routes']) != 1 or j in been: return None
        been.add(j); t = next(iter(y['routes'].values()))
def direct(spec):
    """mistakes that stand in one step: they can be seen without following a way"""
    bad = set(); parts = spec.get('parts', {})
    for at, m in [(b['stage_id'], b['inside']) for b in spec['stages']] + [(f'part {n}', x) for n, x in parts.items()]:
        ids = [s['stage_id'] for s in m['stages']]; by = dict(zip(ids, m['stages'])); zero = used_up(spec, m.get('loops', {})) | {f"{x['stage_id']}.{n}" for x in m['stages'] if x.get('part') in parts for n in used_up(spec, parts[x['part']].get('loops', {}))}
        for i, s in enumerate(m['stages']):
            w = f"{at}/{s['stage_id']}"; place = lambda t: ('to', ids[i + 1] if t == 'next' else t['goto']) if t == 'next' or 'goto' in t else ('end', t['end']); to = {o: {place(t) for t in leaves(r)} for o, r in s['routes'].items()}
            acts = lambda x: x[0] == 'to' and (by[x[1]].get('kind') in ('do', 'action') or 'actions' in by[x[1]]); asks = lambda x, who: x[0] == 'to' and by[x[1]].get('who') == who
            if s.get('kind') == 'ask':
                n = s.get('no')
                if 'sections' in spec.get('texts', {}).get(s['question'], {}) and 'reads' not in s: bad.add(('bad_sections', w)) # of which text?
                if n and (any(acts(x) for x in to[n]) or 'lines' not in s and any(to[n] & to[o] for o in to if o != n)): bad.add(('no_way_for_no', w))
                if any(x[0] == 'end' or acts(x) and by[x[1]].get('kind') != 'task' for o in s.get('takes_words', {}) for x in to[o]): bad.add(('bad_words', w))
            for o, means in s.get('means', {}).items() if s.get('who') == 'orchestrator' else ():
                if type(means) is str and surely(m['stages'], ids, i, s, o, zero) not in (None, means): bad.add(('bad_meaning', f'{w}.{o}: it says {means}'))
            if s.get('who') == 'orchestrator' and any(x[0] == 'end' or not (asks(x, 'person') or asks(x, 'by_level') or by[x[1]].get('kind') in ('look', 'record') or 'part' in by[x[1]]) for x in to[s['handover']]): bad.add(('no_way_to_the_person', w))
            if s.get('kind') == 'task' and any(x == ('to', s['stage_id']) or asks(x, 'orchestrator') for x in to.get(NO_AI, ())): bad.add(('not_allowed_leads_on', w))
            if ('actions' in s or s.get('kind') == 'action') and any(not (x[0] == 'to' and by[x[1]].get('kind') == 'look') for x in to.get('unknown', ())): bad.add(('unknown_must_look', w))
    return bad
def _loops(M, at): # the counters of the map at this place
    m = M.spec
    if at == ('flow',): return m.get('loops', {})
    m = M.parts[M.spec['on_message']] if at[0] == 'message' else M.blocks[at[1]]['inside']; rest = list(at[1:] if at[0] == 'message' else at[2:])
    while rest:
        x = rest.pop(0); m = M.parts[rest.pop(0)] if x == '!' else next(s for s in m['stages'] if s['stage_id'] == x)
        if 'part' in m: m = M.parts[m['part']]
    return m.get('loops', {})
def circles(M):
    """A circle is all right if a person is asked in it, or if it has a counter that nothing in the same circle sets back. A round that got further, or only followed main, needs none, except on a circle with a way of `not_allowed`. The app has no guarantee that takes the place of this rule: without a count a circle of looks would go round for ever."""
    out = set()
    alone = [w for w in M.ways if not M.person(w.src) and not M.person(w.dst) and 'by_person' not in w.marks]
    def rings(ways):
        nxt = {}
        for w in ways: nxt.setdefault(w.src, []).append(w.dst); nxt.setdefault(w.dst, [])
        num, low, on, stack, k = {}, {}, set(), [], 0
        for r in list(nxt):
            if r in num: continue
            num[r] = low[r] = k; k += 1; stack.append(r); on.add(r); work = [(r, iter(nxt[r]))]
            while work:
                v, it = work[-1]
                for x in it:
                    if x not in num: num[x] = low[x] = k; k += 1; stack.append(x); on.add(x); work.append((x, iter(nxt[x]))); break
                    if x in on: low[v] = min(low[v], num[x])
                else:
                    work.pop()
                    if work: low[work[-1][0]] = min(low[work[-1][0]], low[v])
                    if low[v] == num[v]:
                        ring = set()
                        while True:
                            x = stack.pop(); on.discard(x); ring.add(x)
                            if x == v: break
                        if len(ring) > 1 or v in nxt[v]: yield ring
    def shortest(ways, a, b): # from a to b
        nxt = {}; came = {a: None}; line = [a]
        for w in ways: nxt.setdefault(w.src, []).append(w.dst)
        for n in line:
            if n == b and len(line) > 1 and came[n] is not None: break
            for x in nxt.get(n, ()):
                if x not in came: came[x] = n; line.append(x)
        way = [b]
        while came.get(way[-1]) is not None: way.append(came[way[-1]])
        return way[::-1]
    def uncounted(ways):
        todo = [ways]
        while todo:
            some = todo.pop()
            for ring in rings(some):
                mine = [w for w in some if w.src in ring and w.dst in ring]; back = {}; by = {}; gone = set()
                for w in mine:
                    for c in w.counts: by.setdefault(c, []).append(w); back.setdefault(c, 0)
                    for c in w.resets | w.fresh: back[c] = back.get(c, 0) + 1
                good = [c for c in by if not back[c]]
                for c in good: # nothing here sets this counter back, so its ways end every circle they are in; what only they set back counts from then on
                    for w in by.get(c, ()):
                        if id(w) in gone: continue
                        gone.add(id(w))
                        for x in w.resets | w.fresh:
                            back[x] -= 1
                            if not back[x]: good.append(x)
                left = [w for w in mine if id(w) not in gone]
                if len(left) == len(mine): yield mine
                else: todo.append(left)
    for mine in uncounted([w for w in alone if not w.marks & {'progress', 'main'}]):
        best = min(([w.src, *shortest(mine, w.dst, w.src)] for w in mine), key=len); out.add(('circle_without_count', ' > '.join(map(called, best))))
    for mine in uncounted(alone):
        for w in mine:
            if 'no_ai' in w.marks: out.add(('circle_without_count', ' > '.join(map(called, [w.src, *shortest(mine, w.dst, w.src)]))))
    return out
def check(spec, piece=3):
    """[(code, where)], empty if the flow is good for this piece"""
    from pieces import later, piece as needs
    bad = shape(spec) or [('not_built_yet', x) for x in later(spec, piece)] or names(spec) or rules(spec) # what comes later is refused before any map is opened
    if not bad: bad = sorted(twice(spec) | (boxes(spec) if needs(spec) == 1 else set()))
    return list(dict.fromkeys(bad))
def look_at(spec): # what the checker can't decide: somebody looks at these steps in the review
    M = Map(spec, locked); out = []
    for p, s in M.step.items():
        if '!' in p: continue
        say = [f"repaired by {s['on_failed']}"] if 'on_failed' in s else []; say += [f"progress by {s['progress']}"] if 'progress' in s else []; say += [f"only main moved: {s['main_moved']}"] if 'main_moved' in s else []
        if s.get('work') == 'review' and 'reviewer' not in s: say.append('a check without `reviewer`: the setting "Who may check" decides alone')
        if 'join' in s: say.append('does `join` name every ending that is not good before the good one?')
        for w in M.out.get(p, ()):
            if w.marks & {'no_ai', 'nobody', 'empty'}: say.append(f'{w.option} leads to {called(w.dst)}')
            if 'no' in w.marks: say += [f'after its no and a look come the actions of {called(q)}' for q in sorted(M.reach([w], through=lambda q: M.soft(q) or M.kind(q) == 'next')) if M.acts(q)]
            if 'words' in w.marks and M.acts(w.dst): say.append(f'its words go to {called(w.dst)}, which has actions')
        out += [f'{called(p)}: {x}' for x in dict.fromkeys(say)]
    return out
BIGGEST = 2_000_000
def read(text):
    """a file is read strictly: no name twice, no numbers that aren't numbers, nothing nested without end. ValueError if it is none. A number too long to read and half a character are read all the same: `check` says `wrong_type` to them, as to every value that can't be kept"""
    def once(pairs):
        if len(pairs) != len({k for k, _ in pairs}): raise ValueError('a name twice in one object')
        return dict(pairs)
    def never(x): raise ValueError(x)
    data = text if type(text) is bytes else text.encode('utf-8', 'surrogatepass')
    if len(data) > BIGGEST: raise ValueError(f'more than {BIGGEST} bytes')
    try: d = json.loads(data.decode('utf-8'), object_pairs_hook=once, parse_constant=never, parse_int=lambda x: int(x) if len(x) < 20 else float(x)); json.dumps(d); return d
    except RecursionError: raise ValueError('nested too deep')
def load(path):
    with open(path, 'rb') as f: return read(f.read(BIGGEST + 1))
if __name__ == '__main__':
    H = os.path.dirname(os.path.abspath(__file__)); wrong = 0; n = 0; args = sys.argv[1:]; piece = 3
    if args[:1] == ['--piece']:
        if args[1:2] not in (['1'], ['2'], ['3']): sys.exit('--piece needs 1, 2 or 3')
        piece = int(args[1]); args = args[2:]
    plain = lambda x: re.sub(r'[\x00-\x1f\x7f]', '?', str(x)).encode('utf-8', 'backslashreplace').decode()
    def see(right, *what): global wrong, n; n += 1; wrong += not right; print('ok ' if right else 'BAD', *map(plain, what))
    for f in args or sorted(glob.glob(H + '/valid/*.json')):
        try: d = load(f); b = check(d, piece)
        except (ValueError, OSError) as e: see(False, os.path.basename(f), f'not a flow file: {e}'); continue
        see(not b, os.path.basename(f), *b)
        for x in look_at(d) if args and not b else []: print('    look at', x)
    if not args:
        round_ = lambda x: {k: round_(x[k]) for k in reversed(x)} if type(x) is dict else [*map(round_, x)] if type(x) is list else x; turned = [] # the same file with the names in every object in the other order
        def codes_of(flow, piece=3): got = {c for c, _ in check(flow, piece)}; turned.extend([flow] * ({c for c, _ in check(round_(flow), piece)} != got)); return sorted(got)
        for f in glob.glob(H + '/valid/*.json'): codes_of(load(f))
        see(all(d['ended_by'] in ACTIONS and 'ended_by' not in ACTIONS[d['ended_by']] for d in ACTIONS.values() if 'ended_by' in d) and all(set(w['tools']) <= set(TOOLS) and set(w['actions']) <= set(ACTIONS) for w in WORK.values()) and all(type(m.get(x)) is bool for m in KEYS.values() for x in ('always_asks', 'only_the_person_changes_it')), 'actions.json: everything it names is in it, every mark is written out')
        for f in sorted(glob.glob(H + '/invalid/*.json')) + sorted(glob.glob(H + '/cases/*.json')) + sorted(glob.glob(H + '/held/*.json')):
            d = json.load(open(f)); got = codes_of(d['flow'], d.get('piece', 3)); see(got == d['expect'], os.path.relpath(f, H), got if got == d['expect'] else f"{got}, expected {d['expect']}")
        see(not turned, 'the order of the names in a file changes nothing', len(turned))
        V = json.load(open(H + '/messages/state-values.json'))
        for c in V['cases']:
            try: got = why_refused(V['fields'], json.loads(c['state'], object_pairs_hook=lambda p: dict(p) if len(p) == len({k for k, _ in p}) else 1 / 0))
            except (ValueError, ZeroDivisionError): got = 'invalid_state'
            see(got == c['refused'], 'state-values:', c['name'], '' if got == c['refused'] else got)
        for name, t in (('nothing', ''), ('a name twice', '{"a": 1, "a": 2}'), ('not a number', '{"a": NaN}'), ('200,000 brackets', '[' * 200000 + ']' * 200000), ('too big', ' ' * (BIGGEST + 1)), ('too big in bytes, not in characters', '"' + 'é' * (BIGGEST // 2) + '"'), ('no text', b'"\xff"')):
            try: read(t); see(False, 'no file: ' + name)
            except ValueError: see(True, 'no file: ' + name)
        for f in sorted(glob.glob(H + '/cases/files/*.json')): # flow files as they lie on a disk, each without a frame around it: a program that reads one must not stop at it
            try: got = sorted({c for c, _ in check(load(f), 1)})
            except ValueError as e: got = [str(e)[:60]]
            want = [] if 'kept' in os.path.basename(f) else ['wrong_type']; see(got == want, os.path.relpath(f, H), *got)
        long = json.load(open(H + '/invalid/r4-parts-41-deep.json'))['flow']; long['parts'] = {f'p{i}': {'stages': [{**long['stages'][0]['inside']['stages'][0], 'part': f'p{i + 1}'}]} for i in range(1050)} | {'p1050': long['parts']['p41']}
        see([c for c, _ in check(long, 1)] == ['not_built_yet'] and [c for c, _ in check(long)] == ['too_big'], '1,050 parts in a row: an answer for every piece')
        text = open(H + '/CONTRACT.md').read(); chapter = text.split('## 1. ')[1].split('\n## 2. ')[0]
        E = [json.load(open(f)) for f in sorted(glob.glob(H + '/invalid/*.json')) + sorted(glob.glob(H + '/cases/*.json')) + sorted(glob.glob(H + '/held/*.json'))]; codes = {c for d in E for c in d['expect']}
        see(not (m := sorted(c for c in codes if f'`{c}`' not in text)), 'CONTRACT.md names every code', *m)
        source = ''.join(open(f'{H}/{x}.py').read() for x in ('shape', 'flowmap', 'check', 'pieces')); known = set(re.findall(r"'([a-z]+(?:_[a-z]+)+)'", source))
        see(not (m := sorted(c for c in codes if c not in known)), 'every expected code is one the checker has', *m)
        table = set(re.findall(r'^\| `([a-z-]+)` \|', chapter, re.M)); see(not (m := sorted({g for d in E for g in d.get('held_by', ())} - table - {'later'})), 'what the app holds has its guarantee', *m); files = {os.path.basename(f)[:-5]: json.load(open(f)) for f in glob.glob(H + '/messages/*.json')}
        see(table == (g := {k for k, v in files.items() if type(v) is dict and 'guarantee' in v}), 'every guarantee has its cases, and the other way round', *sorted(table ^ g))
        see(not (m := sorted(k for k in files if f'{k}.json' not in text and k not in table)), 'CONTRACT.md names every file of cases', *m)
        see(not (m := sorted({k for k, v in files.items() if type(v) is dict for l, x in v.items() if type(x) is list and l != 'table' for c in x if type(c) is dict and 'name' in c and c.get('piece') not in (1, 2, 3)})), 'every case names its piece', *m)
        count = lambda g: [sum(c['piece'] == i for l, x in files[g].items() if type(x) is list for c in x) for i in (1, 2, 3)]; plan = open(H + '/GUARANTEES-TO-BUILD.md').read(); rows = {m[1]: [int(x) for x in m[2].split(' | ')] for m in re.finditer(r'^\| \d+ \| `([a-z-]+)`.* \| (\d+ \| \d+ \| \d+) \|$', plan, re.M)}; whole_ = [sum(x) for x in zip(*rows.values())]
        see(set(rows) == table and all(count(g) == r for g, r in rows.items()) and f'Together {sum(whole_)} cases: {whole_[0]} for piece 1, {whole_[1]} for piece 2, {whole_[2]} for piece 3.' in plan, 'GUARANTEES-TO-BUILD.md has the right numbers', *[g for g, r in rows.items() if count(g) != r])
        print(n, 'checked,', wrong, 'wrong')
    sys.exit(bool(wrong))

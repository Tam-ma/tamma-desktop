#!/usr/bin/env python3
"""A shared step is a flow file with exactly one block. Where a flow uses it, its source says {"stage_id", "step", "given", "routes"}, and
publishing writes the block out in full. App and server only ever see the written-out file.   python3 -I expand.py   plays steps/"""
import copy, json, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from check import check
class No(Exception): pass
WORDS = {'routes', 'loops', 'set', 'means', 'opens', 'takes_words', 'needs', 'options', 'words', 'lines'} # fields whose keys are words the flow chose
def as_step(f):
    """why this flow file can't be used as a step, or None"""
    if check(f): return f'not a good flow: {check(f)}'
    if len(f['stages']) != 1: return 'a step has exactly one block'
    b = f['stages'][0]
    if any(t != {'end': o} for o, t in b['routes'].items()): return 'every result ends the flow with the same word'
    if f.get('loops'): return 'outer loops belong to a flow'
def named(o, *keys, words=False):
    """everything these keys name; without keys: every part that something in this file calls or names. `words`: the keys of this object are words the flow chose, never fields"""
    keys = keys or ('part', 'on_failed')
    if isinstance(o, list): return set().union(*(named(v, *keys) for v in o))
    if not isinstance(o, dict): return set()
    return {v for k, v in o.items() if k in keys and isinstance(v, str) and not words}.union(*(named(v, *keys, words=not words and k in WORDS) for k, v in o.items()))
def expand(source, steps):
    out = copy.deepcopy(source); out['stages'] = []
    for b in source['stages']:
        if 'step' not in b: out['stages'].append(copy.deepcopy(b)); continue
        me = b['stage_id']; name = b['step']; given = b.get('given', {})
        if set(b) - {'stage_id', 'title', 'step', 'given', 'routes', 'state'}: raise No(f'{me}: only name, title, given, routes and state are the flow\'s')
        if name not in steps: raise No(f'{me}: no step {name}')
        f = copy.deepcopy(steps[name]); bad = as_step(f)
        if bad: raise No(f'{name}: {bad}')
        if set(b['routes']) != set(f['stages'][0]['options']): raise No(f'{me}: the step ends with {f["stages"][0]["options"]}')
        # The flow says for all its steps how a message is read and who repairs a step that broke off; the step's own two parts are for it alone.
        own = {f.pop('on_message', None), f.pop('on_failed', None)}; f['parts'] = f.get('parts', {}); need, todo = set(), [f['stages']]
        while todo:
            more = {n for n in named(todo.pop()) if n in f['parts']} - need; need |= more; todo += [f['parts'][n] for n in more]
        f['parts'] = {n: v for n, v in f['parts'].items() if n in need or n not in own and not any(n in named(f['parts'][p]) for p in own & set(f['parts']))}
        for k, key in (('texts', 'question'), ('settings', 'setting')): f[k] = {n: v for n, v in f.get(k, {}).items() if n in named([f['stages'], f['parts']], key)}
        new = {k: {n: f'{me}_{n}' for n in f.get(k, {})} for k in ('settings', 'parts', 'texts')}; used = set()
        def fill(x):
            def one(m):
                if m[1] not in given: raise No(f'{me}: nothing given for {{{m[1]}}}')
                used.add(m[1]); return given[m[1]]
            return re.sub(r'\{([a-z_]+)\}', one, x)
        def go(o, field=None, names=False): # `names`: the keys of this object are words of the flow, never fields
            if isinstance(o, list): return [go(v, field) for v in o]
            if isinstance(o, str): return fill(o) if field in ('brief', 'acceptance_checks') else o
            if not isinstance(o, dict): return o
            ref = lambda k, v: isinstance(v, str) and not names and {'setting': 'settings', 'part': 'parts', 'on_failed': 'parts', 'question': 'texts'}.get(k)
            return {k: new[ref(k, v)].get(v, v) if ref(k, v) else go(v, None if names else k, not names and k in WORDS) for k, v in o.items()}
        inside = go(f['stages'][0]['inside'])
        if out['on_message'] == 'beside': inside.pop('on_message', None) # nothing reads a message there, so no way leads on from one
        for k in new:
            for n, v in f.get(k, {}).items():
                if new[k][n] in out.setdefault(k, {}): raise No(f'{me}: {new[k][n]} is there twice')
                out[k][new[k][n]] = go(v)
        if set(given) != used: raise No(f'{me}: nothing asks for {sorted(set(given) - used)}')
        out['stages'].append({'stage_id': me, 'title': b.get('title', f['stages'][0].get('title', name)), 'options': f['stages'][0]['options'], 'routes': b['routes'], 'state': b.get('state', {}), 'inside': inside})
    bad = check(out) # what is handed out is checked as it is written out: every name in it, every setting, every way
    if bad: raise No(f'written out it is not a good flow: {bad}')
    return out
if __name__ == '__main__':
    H = os.path.dirname(os.path.abspath(__file__)); L = lambda p: json.load(open(f'{H}/steps/{p}.json')); step = L('read-project'); src = L('plan.source'); got = expand(src, {'read-project': step}); wrong = 0
    def see(n, right): global wrong; wrong += not right; print('ok ' if right else 'BAD', n)
    see('the step alone is a good flow', as_step(step) is None); see('written out it is a good flow', not check(got)); see('exactly as plan.json', got == L('plan')); see('used twice in one flow', len({b['stage_id'] for b in got['stages'] if 'inside' in b}) == 4 and 'read_code_tries' in got['settings'] and 'read_docs_tries' in got['settings'])
    # a step with its own parts, and one step of it that names a third
    own = json.load(open(f'{H}/valid/what-comes-in-between.json')); b = copy.deepcopy(step); a = copy.deepcopy(src); reader, mender = own['on_message'], own['on_failed']
    for f in (a, b): f.update(on_message=reader, on_failed=mender); f.setdefault('parts', {}).update({n: copy.deepcopy(own['parts'][n]) for n in (reader, mender)}); need = [f['parts'][n] for n in (reader, mender)]; [f.setdefault(k, {}).update({n: copy.deepcopy(v) for n, v in own[k].items() if n in named(need, key)}) for k, key in (('texts', 'question'), ('settings', 'setting'))]
    b['stages'][0]['inside']['on_message'] = {'it_changes_the_work': 'stopped'}; b['parts']['mend_reading'] = copy.deepcopy(own['parts'][mender]); next(s for s in b['stages'][0]['inside']['stages'] if s.get('kind') in ('task', 'look'))['on_failed'] = 'mend_reading'
    b['stages'][0]['inside']['stages'].insert(0, {'stage_id': 'what_is_there', 'kind': 'look', 'options': ['seen'], 'routes': {'seen': 'next'}}) # this one is repaired by the part of the whole flow
    for x in a['stages']:
        if 'inside' in x: x['inside']['on_message'] = {'it_changes_the_work': {'goto': 'work'}}
    both = expand(a, {'read-project': b}); see('the flow\'s reading part and repair part count, the step\'s own are left out', set(both['parts']) == {reader, mender, 'read_code_mend_reading', 'read_docs_mend_reading'}); see('a repair part that a step names comes along under its new name', 'read_code_mend_reading' in named(both) and 'mend_reading' not in named(both)); see('and it is a good flow', not check(both))
    beside = copy.deepcopy(src); beside['on_message'] = 'beside'; alone = copy.deepcopy(b); alone['stages'][0]['inside']['stages'] = [{k: v for k, v in s.items() if k != 'on_failed'} for s in alone['stages'][0]['inside']['stages']]; alone.pop('on_failed'); alone['parts'] = {reader: alone['parts'][reader]}
    for k, key in (('texts', 'question'), ('settings', 'setting')): alone[k] = {n: v for n, v in alone[k].items() if n in named([alone['stages'], alone['parts']], key)}
    got = expand(beside, {'read-project': alone}); see('a step that says what a message changes, in a flow where nobody reads one', not check(got) and all('on_message' not in x['inside'] for x in got['stages']))
    # a step whose number of checks is a setting: the list comes along under its new name
    many = json.load(open(f'{H}/valid/review-loop.json')); one = many['stages'][0]; one['routes'] = {o: {'end': o} for o in one['options']}; many['outcomes'] = one['options']; many['says_done'] = ['good']; two = copy.deepcopy(src); two['stages'] = [{'stage_id': n, 'step': 'check', 'routes': {'good': 'next' if n == 'first' else {'end': 'completed'}, 'stopped': {'end': 'stopped'}}} for n in ('first', 'second')]
    got = expand(two, {'check': many}); see('the list that says how many checks run comes along, once for each use', {'first_reviewers', 'second_reviewers'} <= set(got['settings']) and [s['for_each'] for b in got['stages'] for s in b['inside']['stages'] if 'for_each' in s] == [{'setting': 'first_reviewers'}, {'setting': 'second_reviewers'}])
    def refused(n, change):
        a, b = copy.deepcopy(src), copy.deepcopy(step); change(a, b)
        try: expand(a, {'read-project': b}); see(n, False)
        except No: see(n, True)
    refused('a result without a way', lambda a, b: a['stages'][0]['routes'].pop('stopped')); refused('a text nobody asks for', lambda a, b: a['stages'][0]['given'].update(more='x')); refused('a step with two blocks', lambda a, b: b['stages'].append({**copy.deepcopy(b['stages'][0]), 'stage_id': 'second'}))
    words = copy.deepcopy(src); w = copy.deepcopy(step); x = w['stages'][0]['inside']['stages'][0]; x['options'] += ['setting', 'question']; end = x['routes']['done'] = {'end': 'done', 'because': 'read'}; x['routes'].update(setting={**end, 'because': 'word_one'}, question={**end, 'because': 'word_two'}); got = expand(words, {'read-project': w}); see('choices named like a field stay as they are', {'setting', 'question'} <= set(got['stages'][0]['inside']['stages'][0]['routes']))
    refused('a place in a brief that nobody fills', lambda a, b: a['stages'][0].pop('given'))
    refused('a flow that is no good once it is written out', lambda a, b: a['stages'][0]['routes'].update(done={'goto': 'nowhere'}))
    refused('a step that does not exist', lambda a, b: a['stages'][0].update(step='read-all')); refused('the flow changes the inside', lambda a, b: a['stages'][0].update(inside={'stages': []}))
    sys.exit(bool(wrong))

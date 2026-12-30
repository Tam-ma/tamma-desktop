#!/usr/bin/env python3
"""Reference of the server side: state + report -> next block or end. Not the product; it shows what the message files mean.
Every message goes three steps: check it strictly, work out the next state AND the whole answer, then save both in one go. So on a
refusal, and on any fault before the last line, nothing has changed. All three together are one operation for each run: a second message
to the same run waits until the first is through, and `save` refuses if the run has changed since it was read.
python3 -I server.py    plays the message files, then sends thousands of right and wrong messages and looks that nothing raises or half saves"""
import collections, contextlib, copy, hashlib, itertools, json, os, random, re, sys, threading
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from check import check, why_refused, leaves, every, load, NAME, UUID, VERSION, STOP
from expand import named
from pieces import piece
NUMBER = re.compile(r'(0|[1-9][0-9]{0,8})(\.(0|[1-9][0-9]{0,8})){2}\Z')
class No(Exception):
    def __init__(s, status, code): s.status, s.code = status, code
class Changed(Exception):
    """the run was saved by somebody else since it was read: read it again and decide again. `now`: what stands there instead"""
    def __init__(s, now): s.now = now
def ends_as_done(f, b): return [o for o in b['options'] if any(isinstance(t, dict) and t.get('end', STOP) != STOP for t in leaves(b['routes'][o]))] # the results that can end the run otherwise than `stopped`; some of them can also go on
def handed(f, b):
    """what goes out with a block: the version of the form, the block as it is in the file, the parts, settings and texts it uses, which parts the app itself opens, and which of its results end the run as done"""
    mine = {k: f[k] for k in ('on_message', 'on_failed') if f.get(k) in f.get('parts', {})}; need, todo = set(), [b['inside'], [{'part': p} for p in mine.values()]]
    while todo:
        more = {p for p in named(todo.pop()) if p in f.get('parts', {})} - need; need |= more; todo += [f['parts'][p] for p in more]
    parts = {p: f['parts'][p] for p in f.get('parts', {}) if p in need}; all_ = [b['inside'], parts]
    return {'form_version': f['form_version'], 'piece': piece(f), 'definition': b, 'app_parts': mine, 'ends_as_done': ends_as_done(f, b), 'parts': parts, 'settings': {n: v for n, v in f.get('settings', {}).items() if n in named(all_, 'setting')}, 'texts': {n: v for n, v in f.get('texts', {}).items() if n in named(all_, 'question')}}
def at_limit(f, r):
    """the outer counters of this block that are used up: the next time their way is wanted, `else` is taken. The app has to know it before it reports"""
    b = next(b for b in f['stages'] if b['stage_id'] == r['block'])
    return sorted({t['loop'] for w in b['routes'].values() for t in every(w) if 'loop' in t and r['loops'].get(t['loop'], 0) >= f['settings'][f['loops'][t['loop']]['max']['setting']]['default']})
def exact(x):
    """THE place where a value is read, written out and compared, whatever it is: the server's own writing of it, or None if it has none (a number no program writes, something nested without end). None is never the writing or the hash of anything else, so what can't be read is damage of that one entry and never an error. 1 and true aren't the same"""
    try: return json.dumps(x, sort_keys=True, allow_nan=False)
    except Exception: return None
def hash_of(x): t = exact(x); return t and hashlib.sha256(t.encode()).hexdigest()
def next_place(f, r, block, result, state):
    """the run after this report, as a new record; the old one isn't touched"""
    r = copy.deepcopy(r); r['state'].update(state); ids = [x['stage_id'] for x in f['stages']]; way = f['stages'][ids.index(block)]['routes'][result]
    while True:
        if way == 'next': to = ids[ids.index(block) + 1]; break
        if 'if' in way:
            t = way['if']; v = {**r['inputs'], **r['state']}[t['field']]; way = way['then' if (exact(v) == exact(t['is']) if 'is' in t else v >= t['at_least']) else 'else']; continue
        if 'loop' in way: # a limit of 3: three times the way is taken, the fourth time `else`
            if r['loops'].get(way['loop'], 0) >= f['settings'][f['loops'][way['loop']]['max']['setting']]['default']: way = way['else']; continue
            r['loops'][way['loop']] = r['loops'].get(way['loop'], 0) + 1
        for l in way.get('reset', []): r['loops'][l] = 0
        to = way.get('goto'); break
    if to: r['block'] = to; r['number'] += 1
    else: r['ended'] = way['end']
    return r
def first(f): return {'number': 1, 'block': f['stages'][0]['stage_id'], 'ended': None, 'loops': {}, 'taken': [], 'state': {n: d['default'] for b in f['stages'] for n, d in b['state'].items()}} # where every run begins
def sure(x):
    if not x: raise ValueError # only while something stored is judged: it is damaged
def older(f): return 'form_version' not in f or type(f['form_version']) is str and f['form_version'] != VERSION
def mark(n, v, f, out=False): return {'flow': n, 'version': v, 'hash': hash_of(f), 'withdrawn': out} # what is written down when a flow is published, and once more when that version is withdrawn
def name_in(f): return f.get('workflow_id') if type(f) is dict else None # the database keeps a definition only as JSON, so its kind comes first
def note(i, r): return {'person': r['person'], 'hash': hash_of([i, r])} # what is written down about a run whenever its record is saved
def end_of(i, person): return {'run': i, 'person': person, 'hash': hash_of([i, person])} # the end of a run whose record can't be trusted. Its run stands in it three times: as the key, as `run` and in the hash
def reports(r):
    """the saved reports in their order: number, block, result, state. They are a list, the first one is number 1: a list comes back from JSON as it was, numbers as keys would come back as texts. Each is a list of three texts, the state in the server's own writing"""
    sure(type(r['taken']) is list)
    for k, x in enumerate(r['taken'], 1): sure(type(x) is list and [type(y) for y in x] == [str] * 3); state = json.loads(x[2]); sure(exact(state) == x[2]); yield k, x[0], x[1], state
def played(f, r):
    """where the saved reports lead, played one after the other from the start"""
    sure(not why_refused(f.get('inputs', {}), r['inputs'])); x = {**first(f), 'inputs': r['inputs']}
    for k, block, result, state in reports(r):
        sure(x['ended'] is None and k == x['number'] and block == x['block']); b = next(b for b in f['stages'] if b['stage_id'] == block)
        sure(result in b['options'] and not why_refused(b['state'] if result != STOP else {}, state)); x = next_place(f, x, block, result, state)
    return x
Who = collections.namedtuple('Who', 'person pays') # who asks, and whether the subscription runs
Seen = collections.namedtuple('Seen', 'over whole fair entry')
RUN = 'runs', 'notes', 'ends' # what is stored about a run, each under its id
def about_run(t, i, who=None):
    """everything that is stored about the id `i`. `free`: nothing names it, also no hash with the person `who`, who asks for a new run. `person`: whose it is, if all of it names the same one; `named`: everybody who is named there. `agree`: the record is what the note was written about, so it proves its version and the content of it, also after the end.
    An end that stands apart names a run in three places: its key, `run` and the hash. `ended`: two of the three say this run, wherever the end lies. `strange`: another end lies under its key, or one names it of which nobody can tell whose it is. Then the run is damaged"""
    r, m = (t[k].get(i) for k in RUN[:2]); own = []; strange = False; free = not r and not m
    for k, rows in t['ends'].items():
        for e in rows:
            says = lambda j: (j == k) + (j == e['run']) + (e['hash'] in [hash_of([j, p]) for p in {e['person'], *(t[x][j]['person'] for x in RUN[:2] if j in t[x])}]); n = says(i)
            free &= not n and e['hash'] != hash_of([i, who]); own += [e] * (n > 1); strange |= n == 1 and (k == i or max(says(k), says(e['run'])) < 2)
    named = {x['person'] for x in (r, m, *(e for e in own if e == end_of(e['run'], e['person']))) if x} # an end that contradicts itself names nobody
    return Run(r, r is not None and m == note(i, r), free, bool(own), strange, *(named if len(named) == 1 else [None]), named)
def about_flow(t, n):
    """everything that is stored about the flow `n`: under its name, and whatever names it and stands elsewhere. Four say which version there is and what is in it: the definition, its mark, the list of withdrawn ones and every run on it whose record and note agree. `whole`: the versions of which all of them say the same. `lost`: the same, only the definition isn't there. `some`: anything is there at all.
    ONE rule: if not every version is whole (`sound`), this name gets no new start and no new version until it is put right. If all that is missing is definitions (`calm`), they can be put back"""
    flows, marks = t['flows'], t['marks']; pins = {}
    for i, r in t['runs'].items():
        if r['flow'] == n and about_run(t, i).agree: pins.setdefault((n, r['version']), set()).add(r['hash'])
    keys = {k for k in {*flows, *marks, *t['withdrawn']} if n in (k[0], name_in(flows.get(k)), marks.get(k, {}).get('flow'))} | {*pins}
    hashes = lambda k: {marks[k]['hash'], *pins.get(k, ()), *([hash_of(flows[k])] if k in flows else ())} # of the content of this version, whoever names one
    good = {k for k in keys if k in marks and marks[k] == {**marks[k], 'flow': n, 'version': k[1], 'withdrawn': k in t['withdrawn']} and k[0] == n == name_in(flows.get(k, {'workflow_id': n})) and len(hashes(k)) == 1}
    whole = {k[1]: flows[k] for k in good if k in flows}
    return Flow(whole, {k[1]: marks[k] for k in good if k not in flows}, len(whole) == len(keys), good == keys, bool(keys))
Run = collections.namedtuple('Run', 'record agree free ended strange person named'); Flow = collections.namedtuple('Flow', 'whole lost sound calm some')
def part(name): return property(lambda s: s.store[name], lambda s, v: setattr(s, 'store', {**s.store, name: v}))
class Server:
    """the store is one value. A message takes it once and works with that; whoever writes prepares a new one and puts it in place with ONE assignment. So nobody ever sees half of a write, and none can break off in between.
    `marks`: for each version what was written down when it was published, and whether it is withdrawn; `withdrawn`: the list of these once more. `notes`: for each run what was written down when its record was saved. `ends`: the end of a run whose record can't be trusted; it stands apart, so that nothing damaged is written over. Several can lie under one key, so none takes the place of another. `t` below is always the store as this message took it.
    The database makes sure that every entry has its key, that its fields have the right type and that what belongs together is written together (CONTRACT.md, chapter 8). What is left to look for here: something lost, or a value that is wrong but looks right"""
    flows, marks, runs, notes, ends, withdrawn = map(part, ('flows', 'marks', 'runs', 'notes', 'ends', 'withdrawn'))
    def __init__(s, *flows, piece): # which piece this server has is always said, never taken for granted
        s.piece = piece; s.locks = {}; s.door = threading.Lock(); s.fits = 50; s.store = {'flows': {}, 'marks': {}, 'runs': {}, 'notes': {}, 'ends': {}, 'withdrawn': set()}
        for f, v in flows: s.publish(f, v)
    def publish(s, f, v):
        """a flow is checked before anybody can get it: (code, where) of what is wrong, or None"""
        try: bad = check(f, s.piece)
        except RecursionError: return 'wrong_type', 'nested too deep'
        if bad: return bad[0]
        if 'workflow_id' not in f: return 'missing_field', 'workflow_id'
        if type(v) is not str or not NUMBER.match(v): return 'bad_version', str(v)
        n = f['workflow_id']; f = copy.deepcopy(f); m = mark(n, v, f)
        with s.door:
            t = s.store; h = about_flow(t, n) # as it is before this publication, so nothing left over is explained away by it
            if h.calm and v in h.whole: return None if exact(h.whole[v]) == exact(f) else ('version_taken', v) # a version never changes
            back = h.calm and v in h.lost and h.lost[v]['hash'] == m['hash'] # only what is lost may be put back, exactly, and only if nothing else contradicts
            if not back and not h.sound: return 'version_taken', v # a withdrawn number stays taken too: if nothing else is left of it, that alone makes the name unsound
            s.store = {**t, 'flows': {**t['flows'], (n, v): f}, 'marks': {**t['marks'], (n, v): h.lost[v] if back else m}}
    def withdraw(s, n, v):
        """on its mark and in the list, in one write. Also if one of the two says it already"""
        with s.door:
            t = s.store; k = n, v
            if k not in t['marks']: return 'no_block_version', v
            s.store = {**t, 'withdrawn': t['withdrawn'] | {k}, 'marks': {**t['marks'], k: {**t['marks'][k], 'withdrawn': True}}}
    def newest(s, t, n):
        """the newest version that isn't withdrawn. If anything of this flow is damaged or lost, the start is refused: an older one never takes its place silently"""
        h = about_flow(t, n); good = [v for v in h.whole if (n, v) not in t['withdrawn']]
        if not h.some: raise No(404, 'no_block_version')
        if not h.sound: raise No(500, None)
        if not good: raise No(409, 'withdrawn')
        v = max(good, key=lambda x: [int(y) for y in x.split('.')]); return v, s.fit(h.whole[v])
    def fit(s, f):
        """a stored flow that may be handed out. Today's checker isn't asked: a stricter one would stop every open run"""
        if older(f): raise No(409, 'other_form_version')
        if piece(f) > s.piece: raise No(409, 'not_built_yet')
        return f
    def at(s, t, i, r):
        if not r['ended']: f = s.fit(t['flows'][r['flow'], r['version']]) # an older thing is never handed out; the run can still be ended
        return {'status': 200, 'run_id': i, 'flow': r['flow'], 'version': r['version'], 'number': r['number'], 'state': dict(r['state']), **({'ended': r['ended']} if r['ended'] else {'block': r['block'], **handed(f, next(b for b in f['stages'] if b['stage_id'] == r['block'])), 'at_limit': at_limit(f, r)})}
    def owned(s, t, who, i):
        """what is stored about a run of this person, and nothing else about it is looked at"""
        h = about_run(t, i)
        if h.person != who.person: raise No(404, 'unknown_run') # somebody else's run, or one that names two people, looks like none
        return h
    def mine(s, t, who, i):
        """the same, and it is whole. From a damaged one nothing is worked out: a plain refusal, and it can still be ended, before and after"""
        h = s.owned(t, who, i)
        if not s.judge(t, h, i).whole: raise No(500, None)
        return h.record
    def known(s, t, who, i):
        """the ONE door for a new run: None if the id is free. It is taken as long as anything names it, also if nobody can tell whose it is"""
        h = about_run(t, i, who.person)
        if h.free: return None
        if not h.named: raise No(500, None)
        return s.mine(t, who, i)
    def judge(s, t, h, i):
        """the ONE place that judges a run: its record, its note and its flow together. `over`: its end, if there is one that can be shown; `whole`: everything in it is right; `entry`: what the list says of it.
        `cancelled` is the server's own word and may stand on any run. Every other end, and number, block, counters and state, have to be what the saved reports lead to. `fair`: record and note agree, and nothing in the record is known to be wrong"""
        r = h.record; over = 'cancelled' if h.ended or h.agree and r['ended'] == 'cancelled' else None
        if not h.agree: return Seen(over, False, False, None)
        f = t['flows'].get((r['flow'], r['version'])); f = f if hash_of(f) == r['hash'] else None; whole = f is not None and not h.strange and not h.ended # its definition is the one it was started on
        try:
            sure(all(type(r[k]) is dict for k in ('inputs', 'loops', 'state'))); list(reports(r))
            if f is not None and not older(f): x = played(f, r); sure((r['ended'] == 'cancelled' or r['ended'] == x['ended']) and all(exact(r[k]) == exact(x[k]) for k in ('number', 'block', 'loops', 'state'))) # one of another form can't be played
        except Exception: return Seen(over, False, False, None)
        return Seen(r['ended'] if whole else over, whole, True, {k: r[k] for k in ('flow', 'version', 'block', 'computer')} if whole else None)
    def pays(s, who):
        if not who.pays: raise No(403, 'ENTITLEMENT.TAMMA_AI_REQUIRED')
    def fields(s, t, who, declared, sent):
        bad = why_refused(declared, sent)
        if bad: raise No(400, bad)
        if any(d['type'] == 'id' and sent[n] is not None and not ((h := about_run(t, sent[n])).person == who.person and s.judge(t, h, sent[n]).whole) for n, d in declared.items()): raise No(400, 'invalid_state')
    def save(s, t, i, answer=None, **new):
        """the only place that writes a run: the whole answer is there before anything is kept, and everything in `new` is one write. `i`: the id the run was looked up with, never one out of the record"""
        answer = answer or s.at(t, i, new['runs'])
        with s.door:
            now = s.store
            if any(now[k].get(i) is not t[k].get(i) for k in RUN): raise Changed(now)
            s.store = {**now, **{k: {**now[k], i: x} for k, x in new.items()}}
        return answer
    def start(s, t, who, run_id, computer, flow, inputs):
        r = s.known(t, who, run_id)
        if r and r['computer'] != computer: raise No(409, 'other_computer')
        s.pays(who)
        if r: # the same start again only asks where the run is, also when it has ended. It never begins anything
            if r['flow'] != flow or exact(r['inputs']) != exact(inputs): raise No(409, 'run_id_taken')
            return s.at(t, run_id, r)
        v, f = s.newest(t, flow)
        if len(f['stages']) == 1: raise No(409, 'other_way') # a step alone is never started here, it only reports
        s.fields(t, who, f.get('inputs', {}), inputs)
        r = {'person': who.person, 'computer': computer, 'flow': flow, 'version': v, 'hash': hash_of(f), 'inputs': dict(inputs), **first(f)}; return s.save(t, run_id, runs=r, notes=note(run_id, r))
    def report(s, t, who, run_id, computer, flow, version, block, number, result, state):
        r = s.known(t, who, run_id); said_ = [block, result, exact(state)]
        if r is None and s.piece > 2: # only a step started alone may report a run nobody knows, and only from piece 3 on
            h = about_flow(t, flow)
            if h.some and not h.sound: raise No(500, None) # nobody can tell which step it was
            if any(not older(f) and len(f['stages']) == 1 for v, f in h.whole.items() if v == version or version not in h.whole): return s.report_alone(t, who, run_id, computer, flow, version, block, number, result, state)
        if r is None: raise No(404, 'unknown_run')
        if r['computer'] != computer: raise No(409, 'other_computer')
        s.pays(who)
        if (flow, version) != (r['flow'], r['version']): raise No(409, 'not_this_step')
        if 0 < number <= len(r['taken']):
            if r['taken'][number - 1][0] != block: raise No(409, 'not_this_step')
            if r['taken'][number - 1] != said_: raise No(409, 'already_answered')
            return s.at(t, run_id, r)
        if number != r['number'] or block != r['block']: raise No(409, 'not_this_step') # only the number that was handed out last
        if r['ended']: return s.at(t, run_id, r)
        f = s.fit(t['flows'][flow, version]); b = next(x for x in f['stages'] if x['stage_id'] == block)
        if result not in b['options']: raise No(400, 'invalid_result')
        s.fields(t, who, b['state'] if result != STOP else {}, state) # an end carries no state
        new = next_place(f, r, block, result, state); new['taken'].append(said_)
        return s.save(t, run_id, runs=new, notes=note(run_id, new))
    def report_alone(s, t, who, run_id, computer, flow, version, block, number, result, state):
        """a step the person started alone: its one report is the first and last the server hears"""
        s.pays(who)
        h = about_flow(t, flow)
        if version not in h.whole: raise No(404, 'no_block_version')
        f = s.fit(h.whole[version]); b = f['stages'][0]
        if block != b['stage_id'] or number != 1: raise No(409, 'not_this_step')
        if result not in b['options']: raise No(400, 'invalid_result')
        s.fields(t, who, {}, state)
        r = {'person': who.person, 'computer': computer, 'flow': flow, 'version': version, 'hash': hash_of(f), 'inputs': {}, 'number': 1, 'block': block, 'ended': b['routes'][result]['end'], 'loops': {}, 'taken': [[block, result, exact(state)]], 'state': {}}; return s.save(t, run_id, runs=r, notes=note(run_id, r))
    def copy(s, t, who, flow): # the newest good version of a step, to be kept on the computer; the server notes nothing
        if s.piece < 3: raise No(409, 'not_built_yet')
        s.pays(who); v, f = s.newest(t, flow)
        if len(f['stages']) != 1: raise No(409, 'other_way')
        return {'status': 200, 'flow': flow, 'version': v, 'block': f['stages'][0]['stage_id'], **handed(f, f['stages'][0])}
    def where(s, t, who, run_id): return s.at(t, run_id, s.mine(t, who, run_id))
    def end(s, t, who, run_id):
        """needs only the person, so a damaged run can be ended too: if record and note agree, its end goes into them, so it stands there twice. If not, it is written down apart: what was damaged before stays damaged after it. After this message the run is surely over"""
        h = s.owned(t, who, run_id); seen = s.judge(t, h, run_id); answer = {'status': 200, 'run_id': run_id, 'ended': seen.over or 'cancelled'}
        if seen.over: return answer
        if not seen.fair: return s.save(t, run_id, answer, ends=(*t['ends'].get(run_id, ()), end_of(run_id, who.person)))
        r = {**h.record, 'ended': 'cancelled'}; return s.save(t, run_id, answer, runs=r, notes=note(run_id, r))
    def active(s, t, who, m):
        """the open runs. An older app sends neither field and hears nothing of them; a field that is there has to be right"""
        if not {'blocks_v1', 'computer'} & set(m): return {'status': 200}
        if m.get('blocks_v1') is not True or type(m.get('computer')) is not str or not UUID.match(m['computer']): raise No(400, 'invalid_state')
        out = []; runs = {i: about_run(t, i) for i in dict.fromkeys(i for k in RUN for i in t[k])}
        if any(h.person is None and who.person in h.named for h in runs.values()): raise No(500, None) # it may be a run of this person: no answer at all is better than a list without it
        for i, h in runs.items():
            if h.person != who.person or (seen := s.judge(t, h, i)).over: continue
            out.append({'run_id': i, **{k: v for k, v in x.items() if k != 'computer'}, 'on_this_computer': x['computer'] == m['computer']} if (x := seen.entry) else {'run_id': i}) # also a run of which nobody can tell whether it is over
        return {'status': 200, 'blocks_v1_runs': out[:s.fits], 'more': len(out) > s.fits}
    def catalog(s):
        t = s.store; out = [{'flow': n, 'version': v, 'form_version': f['form_version'], 'piece': piece(f)} for n in sorted({k[0] for k in t['flows']}) for v, f in sorted(about_flow(t, n).whole.items()) if (n, v) not in t['withdrawn'] and not older(f)] # a damaged one isn't offered
        return {'workflows': out, 'withdrawn_versions': [{'flow': n, 'version': v} for n, v in sorted(t['withdrawn'] | {k for k, m in t['marks'].items() if m['withdrawn'] and k == (m['flow'], m['version'])})]}
    def do(s, what, m, who):
        """one message. `who` asks belongs to this message: it is fixed before the message waits or reads, and everything below gets it handed on"""
        takes = {'start': ('run_id', 'computer', 'flow', 'inputs'), 'report': ('run_id', 'computer', 'flow', 'version', 'block', 'number', 'result', 'state'), 'where': ('run_id',), 'end': ('run_id',), 'copy': ('flow',)}
        if what not in takes and what != 'active': return {'status': 404, 'code': 'unknown_message'}
        if type(m) is not dict: return {'status': 400, 'code': 'invalid_state'}
        if what == 'active': return s.one(lambda t: s.active(t, who, m)) # an old request: what else it says is as before
        if set(m) - set(takes[what]): return {'status': 400, 'code': 'unknown_field'}
        if set(m) != set(takes[what]) or any(type(v) is not (int if k == 'number' else dict if k in ('inputs', 'state') else str) for k, v in m.items()) or any(not UUID.match(m[k]) for k in ('run_id', 'computer') if k in m) or not -2**31 <= m.get('number', 0) < 2**31: return {'status': 400, 'code': 'invalid_state'}
        with s.lock(m.get('run_id')): return s.one(lambda t: getattr(s, what)(t, who, **m))
    @contextlib.contextmanager
    def lock(s, run):
        """one operation for each run, also when it is made. The lock goes when nobody waits for it any more, so none stays for a run nobody knows"""
        with s.door: l = s.locks.setdefault(run, [threading.RLock(), 0]); l[1] += 1
        try:
            with l[0]: yield
        finally:
            with s.door:
                l[1] -= 1
                if not l[1]: del s.locks[run]
    def one(s, work):
        """it is done again only if what it read really changed since; the same thing in the way twice is no other message, and would be for ever"""
        seen = None
        while True:
            t = s.store
            try: return copy.deepcopy(work(t)) # an answer is a copy: whoever changes it changes nothing here
            except Changed as e:
                if e.now is seen: return {'status': 500}
                seen = e.now
            except No as e: return {'status': e.status, **({'code': e.code} if e.code else {})}
if __name__ == '__main__':
    H = os.path.dirname(os.path.abspath(__file__)); get = lambda p: load(f'{H}/{p}'); F = {**get('valid/state.json'), 'workflow_id': 'sample-flow'}; O = {**get('valid/step-failed.json'), 'workflow_id': 'other-flow'}; P = {**get('steps/read-project.json'), 'workflow_id': 'read-project'}
    M = get('messages/messages.json'); start = M['start']['send']; look = {**M['report']['send'], 'block': 'look', 'number': 1, 'result': 'ready', 'state': {'tracker': 'there'}}; wrong = n = 0
    class One(Server): # for the tests with one person after the other
        person = 'p'; paid = True
        def do(s, what, m, who=None): return super().do(what, m, who or Who(s.person, s.paid))
    fresh = lambda piece=3, **k: One((O, '2.0.0'), (F, '2.0.0'), (P, '1.0.0'), (P, '1.1.0'), piece=piece, **k); kept = lambda S: repr([sorted(getattr(S, x).items()) for x in RUN])
    def lay(T, k, r): f = T.flows.get((r['flow'], r['version'])); r = {**r, 'hash': hash_of(f)} if f else r; T.runs[k] = r; T.notes[k] = note(k, r); T.ends.pop(k, None); return r # a record as the server would have saved it, with its note
    def put_flow(T, f, v): T.flows[f['workflow_id'], v] = f; T.marks[f['workflow_id'], v] = mark(f['workflow_id'], v, f) # as if it had been published, whatever the checker says today
    def see(name, right, *more): global wrong, n; n += 1; wrong += not right; print('ok ' if right else 'BAD', name, *([] if right else more))
    def play(S, what, name, m, want):
        was = S.runs.get(m.get('run_id')); runs = len(S.runs); before = kept(S); got = S.do(what, m); now = S.runs.get(m.get('run_id')); at = lambda r: r and (r['number'], r['ended'])
        right = all(got.get(k) == v for k, v in want.items() if k not in ('moved', 'new_run')) and want.get('moved', at(was) != at(now)) == (at(was) != at(now)) and want.get('new_run', len(S.runs) > runs) == (len(S.runs) > runs)
        if got['status'] != 200: right &= kept(S) == before # a refusal changes nothing
        see(name, right, {k: v for k, v in got.items() if k in ('status', 'code', 'number', 'block', 'ended')}, want)
    def opened(**k): S = fresh(**k); S.do('start', start); S.do('report', look); return S
    S = opened()
    for c in get('messages/repeated-report.json')['cases']: play(S, 'report', c['name'], c['send'], c['expect'])
    S = fresh()
    for c in get('messages/repeated-start.json')['cases']:
        g = c.get('given', '')
        if 'reported' in g: S.do('report', look)
        if 'newest' in g: S.publish(F, '2.1.0')
        if 'ended' in g: S.do('end', {'run_id': start['run_id']})
        play(S, 'start', c['name'], c['send'], c['expect'])
    for c in get('messages/late-report.json')['cases']:
        S = opened(); g = c.get('given', ''); S.paid = 'subscription' not in g; S.person = 'q' if 'another person' in g else 'p'
        if 'another device' in g or 'twice' in c['name']: S.do('end', {'run_id': start['run_id']})
        if 'completed' in g: S.do('report', M['report']['send']); S.do('report', M['report_last']['send'])
        play(S, c.get('message', 'report'), c['name'], c['send'], c['expect'])
        if 'then' in c: S.paid = True; S.person = 'p'; play(S, 'report', c['name'] + ', then: ' + c['then']['given'], c['then']['send'], c['then']['expect'])
    S = fresh()
    for c in get('messages/step-alone.json')['server_cases']: S.paid = 'subscription' not in c.get('given', ''); S.person = 'q' if 'another person' in c.get('given', '') else 'p'; play(S, c.get('message', 'report'), c['name'], c['send'], c['expect'])
    for c in get('messages/copy-of-a-step.json')['server_cases']:
        S = fresh(); [S.withdraw('read-project', v) for v in c.get('withdrawn', [])]; S.paid = 'subscription' not in c.get('given', ''); play(S, c.get('message', 'copy'), 'copy: ' + c['name'], c['send'], c['expect'])
    # what the examples for the app say about the server, played on the flow they name
    A = get('messages/actions-in-steps.json'); f = get('valid/actions-in-steps.json'); hand = next(b for b in f['stages'] if b['stage_id'] == 'hand_over')
    for c in A['cases']:
        S = One(({**f, 'workflow_id': 'with-actions'}, '1.0.0'), piece=3); me = {'run_id': start['run_id'], 'computer': start['computer'], 'flow': 'with-actions'}; r = S.do('start', {**me, 'inputs': {}})
        while r.get('block') not in (None, 'hand_over'): b = next(b for b in f['stages'] if b['stage_id'] == r['block']); r = S.do('report', {**me, 'version': '1.0.0', 'block': r['block'], 'number': r['number'], 'result': b['options'][0], 'state': {n: d['default'] for n, d in b['state'].items()}})
        if 'state' in c: see(f"actions-in-steps, {c['name']}: the server takes this report", S.do('report', {**me, 'version': '1.0.0', 'block': 'hand_over', 'number': r['number'], 'result': c.get('result', 'handed_over'), 'state': c['state']})['status'] == 200)
    work = get('valid/what-comes-in-between.json')['stages'][0]['inside']; way = work['on_message']['it_changes_the_work']
    see('message-in-place: a change of the work goes where the block says, and reports nothing', all(c.get('goes_to', way['goto']) == way['goto'] and 'reports' not in c for c in get('messages/message-in-place.json')['cases']))
    W = get('messages/wrong-messages.json'); codes = [x['code'] for x in W['table']]
    for c in W['cases']:
        g = c.get('given', ''); S = opened(); S.paid = 'subscription' not in g; S.person = 'q' if 'another person' in g else 'p'
        if 'withdrawn' in g: S.withdraw('sample-flow', '2.0.0')
        if '3.9.2' in g: put_flow(S, {k: v for k, v in F.items() if k != 'form_version'}, '2.1.0') # an older thing in the store
        if 'piece 1' in g: S.piece = 1
        play(S, c['message'], 'wrong: ' + c['name'], c['send'], c['expect'])
    see('every code of the table has a case', set(codes) - {'(as today)', '(no code)'} == {c['expect']['code'] for c in W['cases']}, set(codes) - {'(as today)', '(no code)'} ^ {c['expect']['code'] for c in W['cases']})
    def same(name, got, want): want = {k: v for k, v in want.items() if k != 'about_the_rest'}; got = {k: v for k, v in got.items() if k != 'status'}; see('exactly as in the file: ' + name, got == want, sorted(k for k in {*got, *want} if got.get(k) != want.get(k)))
    S = fresh(); same('start', S.do('start', start), M['start']['answer']); S.do('report', look); same('report', S.do('report', M['report']['send']), M['report']['answer']); same('where', S.do('where', M['where']['send']), M['where']['answer']); same('report_last', S.do('report', M['report_last']['send']), M['report_last']['answer'])
    S = opened(); S.do('report', M['report']['send']); same('end', S.do('end', M['end']['send']), M['end']['answer']); C = get('messages/copy-of-a-step.json'); same('copy', S.do('copy', C['copy']['send']), C['copy']['answer']); see('the catalog has the version of the form and the piece', C['catalog']['new_fields']['entries'][0] in S.catalog()['workflows'], S.catalog())
    # the list of open runs, and what is stored damaged. The database keeps keys and types right, so every damage here is something lost or a wrong value that looks right. All of them, once and twice: damage.py
    L = get('messages/open-runs.json'); send = L['send']; S = fresh(); i, j = [x['run_id'] for x in L['answer']['blocks_v1_runs']]; free = '00000000-0000-4000-8000-0000000000bb'; elsewhere = '00000000-0000-4000-8000-000000000009'
    S.do('start', start); S.do('report', look); S.do('start', {**start, 'run_id': j, 'computer': elsewhere}); same('active', S.do('active', send), L['answer']); ids = lambda a: [x['run_id'] for x in a['blocks_v1_runs']]
    no, un = {'status': 500}, {'status': 404, 'code': 'unknown_run'}; q, third = Who('q', True), Who('r', True); me, told = {'run_id': j}, {'run_id': j, **{k: start[k] for k in ('computer', 'flow')}}; over_ = lambda e, k=j: {'status': 200, 'run_id': k, 'ended': e}
    good = {**S.runs[j], 'computer': start['computer']}; half = {**S.runs[i]}; T = opened(); [T.do('report', M[x]['send']) for x in ('report', 'report_last')]; over = {**T.runs[i]}; T = opened(); T.do('report', {**M['report']['send'], 'result': 'stopped', 'state': {}}); stopped = {**T.runs[i]}
    asked = lambda r: (('where', me), ('start', {**told, 'inputs': good['inputs']}), *(('report', {**told, 'version': '2.0.0', 'block': b, 'number': n, 'result': o, 'state': json.loads(c)}) for n, (b, o, c) in enumerate(r['taken'] or [('look', 'ready', exact(look['state']))], 1)))
    def damaged(T=None, fair=False): # what every message says of a damaged run: a plain refusal, in the list with only its id; it can be ended, that stands apart, and it is as damaged after it as before. `fair`: its record and note agree, only its version is damaged; then the end goes into them
        T = T or S; r = T.runs.get(j); was = kept(T); right = [T.do(w, m) == no for w, m in asked(over)] + [me in T.do('active', send)['blocks_v1_runs'], kept(T) == was]; x = {**r, 'ended': 'cancelled'} if fair else 0; things = repr(({**T.runs, j: x}, {**T.notes, j: note(j, x)}) if fair else (T.runs, T.notes)); rows = len(T.ends.get(j, ()))
        return all(right + [T.do('end', me) == over_('cancelled') == T.do('end', me), repr((T.runs, T.notes)) == things, len(T.ends.get(j, ())) == rows + (not fair), j not in ids(T.do('active', send)), T.do('where', me) == no, not T.locks])
    got = {'an older app sends neither field': S.do('active', {}) == {'status': 200}, 'blocks_v1 without computer': S.do('active', {'blocks_v1': True}) == {'status': 400, 'code': 'invalid_state'}}
    got['a field sent as null'] = all(S.do('active', x) == {'status': 400, 'code': 'invalid_state'} for x in ({'blocks_v1': None}, {'computer': None}, {'blocks_v1': None, 'computer': None}, {**send, 'blocks_v1': None}, {**send, 'computer': None}))
    lay(S, j, {**good, 'person': 'q'}); got['a run of another person'] = ids(S.do('active', send)) == [i] and all(S.do(w, me) == un for w in ('where', 'end')); lay(S, j, good); S.fits = 1; a = S.do('active', send); got['more runs than fit'] = a['more'] and len(ids(a)) == 1; S.fits = 50
    S.do('end', me); got['an ended run'] = ids(S.do('active', send)) == [i]; lay(S, j, over); got['`end` for a run that is over'] = S.do('end', me) == over_('completed') and S.do('where', me)['ended'] == 'completed'
    right = []
    for r in (good, half, stopped, over): # one value of the record isn't what the note was written about
        for k, x in (('computer', elsewhere), ('version', '1.0.0'), ('flow', 'other-flow'), ('block', 'link'), ('number', 7), ('ended', 'cancelled'), ('ended', None), ('ended', 'completed'), ('ended', 'stopped'), ('inputs', {'x': 1}), ('loops', {'x': 1}), ('state', {}), ('taken', [])):
            if r[k] != x: lay(S, j, r); S.runs[j] = {**r, k: x}; right.append(damaged() or (k, x))
        lay(S, j, r); S.notes[j] = {**S.notes[j], 'hash': S.notes[i]['hash']}; right.append(damaged())
    got['a run whose record or note has a wrong value'] = all(x is True for x in right) and len(right) > 40
    lay(S, j, {**good, 'person': 'q'}); S.runs[j]['number'] = 7; got['a damaged run of another person'] = all(S.do(w, me) == un for w in ('where', 'end')) and ids(S.do('active', send)) == [i]
    contradict = [dict(good, ended='completed'), dict(good, ended='stopped'), dict(half, ended='completed'), dict(stopped, ended='completed'), dict(over, ended='stopped'), dict(over, ended=None), dict(stopped, ended=None), dict(over, taken=[]), dict(good, number=2), dict(good, block='link'), dict(half, number=1), dict(half, block='look'), dict(half, state=good['state']), dict(half, taken=half['taken'] * 2), *(dict(half, taken=x) for x in ({}, {'1': half['taken'][0]}, [dict.fromkeys(half['taken'][0], False)], [half['taken'][0] + ['x']], [half['taken'][0][:2]], [[*half['taken'][0][:2], look['state']]], [None], 'x')), dict(good, loops={'nobody': 0})] + [{**over, 'taken': [over['taken'][x] for x in w]} for w in ((1, 0, 2), (2, 1, 0), (0, 2, 1), (1, 2), (0, 2))]
    b, o, c = over['taken'][1]; writing = [{**over, 'taken': [over['taken'][0], [b, o, x], *over['taken'][2:]]} for x in (c.replace(': ', ':'), ' ' + c, json.dumps(dict(reversed(json.loads(c).items()))), c[:-1] + ', ' + c[1:], c.replace(c[2], '\\u%04x' % ord(c[2]), 1))]
    got['a record that contradicts its saved reports, though the note agrees with it'] = all((lay(S, j, r), damaged())[1] for r in contradict + writing) and len({exact(r['taken'][1]) for r in writing} | {exact([b, o, c])}) == 6
    got['`cancelled` on any run'] = all((lay(S, j, dict(r, ended='cancelled')), S.do('where', me).get('ended'))[1] == 'cancelled' == S.do('end', me)['ended'] and j not in ids(S.do('active', send)) for r in (good, half, stopped, over))
    got['control: the same runs, undamaged'] = all((lay(S, j, r), all(S.do(w, m)['status'] == 200 for w, m in asked(r)) if r is not good else S.do('start', asked(r)[1][1])['status'] == 200)[1] and S.do('where', me).get('ended') == r['ended'] for r in (good, half, stopped, over))
    lay(S, j, over); got['the same report again, its fields in another order'] = S.do('report', {**told, 'version': '2.0.0', 'block': b, 'number': 2, 'result': o, 'state': dict(reversed(json.loads(c).items()))}).get('ended') == 'completed'
    lay(S, j, dict(good, version='7.0.0')); a = damaged(fair=True); lay(S, j, dict(good, version='7.0.0', ended='cancelled')); got["a run whose flow or version isn't there"] = a and ids(S.do('active', send)) == [i]
    # of another form version: never handed out, and its run can be ended, but only with its mark and its note, like every run
    plain = {k: v for k, v in F.items() if k != 'form_version'}; right = []
    for f in (plain, {**plain, 'form_version': '3.9.2'}, {k: v for k, v in plain.items() if k != 'stages'}):
        put_flow(S, f, '1.9.0')
        for r, want in ((good, None), (half, None), (stopped, 'stopped'), (over, 'completed')):
            lay(S, j, dict(r, version='1.9.0')); a = [S.do(w, m | ({'version': '1.9.0'} if w == 'report' else {})) for w, m in asked(r)]; right.append(all(x == {'status': 409, 'code': 'other_form_version'} if want is None else x.get('ended') == want for x in a) and (j in ids(S.do('active', send))) == (want is None) and S.do('end', me) == over_(want or 'cancelled') and S.do('where', me).get('ended') == (want or 'cancelled'))
            lay(S, j, dict(r, version='1.9.0')); del S.notes[j]; right.append(damaged()); lay(S, j, dict(r, version='1.9.0')); S.runs[j] = {**S.runs[j], 'person': 'q'}; right.append(all(S.do('end', me, w) == un and S.do('active', send, w) == no for w in (q, None))); lay(S, j, dict(r, version='1.9.0')); m_ = S.flows.pop(('sample-flow', '1.9.0')); right.append(damaged(fair=True)); S.flows['sample-flow', '1.9.0'] = m_; right.append(S.do('where', me).get('ended') == 'cancelled')
    got['a run of a flow of another form version'] = all(right); del S.flows['sample-flow', '1.9.0'], S.marks['sample-flow', '1.9.0']
    ids_of = {'r': {'type': 'id', 'of': 'run'}}; lay(S, j, good); right = [S.fields(S.store, Who('p', True), ids_of, {'r': x}) is None for x in (i, j, None)]
    for r, m in ((None, note(j, good)), (good, None), ({**good, 'person': 'q'}, note(j, good)), ({**good, 'number': 7}, note(j, good)), ({**good, 'person': 'q'}, note(j, {**good, 'person': 'q'})), (None, None)):
        for d, x in ((S.runs, r), (S.notes, m)): d.pop(j, None); x and d.update({j: x})
        try: S.fields(S.store, Who('p', True), ids_of, {'r': j}); right.append(False)
        except No as e: right.append(e.code == 'invalid_state')
    for hit in ({}, {('sample-flow', '2.0.0'): {**F, 'about': 'x'}}, {('sample-flow', '2.0.0'): []}): # its version is lost or damaged
        T = opened(); T.flows = {**{k: f for k, f in T.flows.items() if k[0] != 'sample-flow'}, **hit}
        try: T.fields(T.store, Who('p', True), ids_of, {'r': i}); right.append(False)
        except No as e: right.append(e.code == 'invalid_state')
    got["a state value that names a run which isn't this person's, or is damaged"] = all(right); lay(S, j, good)
    class Stuck(One): # a fault in the server itself: `save` says for ever that something changed
        def save(s, *more, **new): raise Changed(s.store)
    T = Stuck((F, '2.0.0'), piece=3); see('it is done again only if something really changed', T.do('start', start) == no and not T.runs and not T.locks)
    # whose run it is: a record or a note lost, swapped, or with a wrong person or id
    def two(other='p', mine_=good, his=over): T = One((F, '2.0.0'), piece=3); lay(T, j, dict(mine_)); lay(T, i, {**his, 'person': other}); return T
    def swap(d, a=i, b=j): d[a], d[b] = d[b], d[a]
    right = {k: [] for k in ('one', 'half', 'names')}
    for r in (good, half, stopped, over):
        for d in ('runs', 'notes'): T = two(mine_=r); T.runs[i]['computer'] = elsewhere; lay(T, i, T.runs[i]); swap(getattr(T, d)); right['one'].append(damaged(T) and T.do('end', {'run_id': i}) == over_('cancelled', i))
        for d in ('runs', 'notes'): T = two(mine_=r); del getattr(T, d)[j]; right['half'].append(damaged(T))
        for hit in (lambda T: swap(T.runs), lambda T: swap(T.notes), lambda T: T.runs[j].update(person='q'), lambda T: T.notes[j].update(person='q')):
            T = two('q', r); hit(T); right['names'] += [T.do(w, m, x) == un for w, m in (*asked(over), ('end', me)) for x in (q, third, None)] + [T.do('active', send, x) == no for x in (q, None)] + [T.do('active', send, third) == {'status': 200, 'blocks_v1_runs': [], 'more': False}]
    got['two runs of one person, each record or each note under the id of the other'] = all(right['one']); got['a run of which only the record or only the note is there'] = all(right['half']); got['a record and a note that name two people'] = all(right['names'])
    T = two(); r = dict(T.runs[j]); T.runs[j] = {**r, 'number': 7}; T.do('end', me); T.runs[j] = r; a = [T.do('where', me) == no, j not in ids(T.do('active', send)), T.do('end', me) == over_('cancelled')]; del T.ends[j]; got['an end that stands apart holds, also if the record is put right later'] = all(a) and T.do('where', me)['status'] == 200
    # an end that stands apart belongs to the run that two of its three places name: its key, `run`, the hash
    right = []; bad = lambda T, k: T.runs.update({k: {**T.runs[k], 'number': 7}}); later = lambda T, w, m, x=None: T.do(w, m, x)
    for hit in (lambda T, e: T.ends.update({i: T.ends.pop(j)}), lambda T, e: e.update(run=i), lambda T, e: e.update(person='q'), lambda T, e: e.update(hash=hash_of([i, 'q'])), lambda T, e: e.update(hash='0' * 64)):
        T = two('q', good, good); r = T.runs[j]; bad(T, j); T.do('end', me); T.runs[j] = r; hit(T, T.ends[j][0]); moved = i in T.ends; pin_ = {'run_id': i}; late = {**told, **{k: M['report']['send'][k] for k in ('version', 'block', 'number', 'result', 'state')}}; a = T.do('where', pin_, q)
        right += [T.do('report', late) == T.do('where', me) == no, T.do('end', me) == over_('cancelled'), ids(T.do('active', send)) == [], ids(T.do('active', send, q)) == [i], a == no if moved else a['status'] == 200]
        rows = list(T.ends.get(i, ())); right += [T.do('end', pin_, q) == T.do('end', pin_, q) == over_('cancelled', i), list(T.ends.get(i, ())) == rows, ids(T.do('active', send, q)) == [], T.do('end', me) == over_('cancelled')]
    T = two('q', good, good); bad(T, j); bad(T, i); T.do('end', me); T.ends[i] = T.ends.pop(j); rows = T.ends[i]; right += [T.do('end', {'run_id': i}, q) == over_('cancelled', i), T.ends[i][:1] == rows, len(T.ends[i]) == 2, T.do('end', me) == over_('cancelled'), len(T.ends) == 1]
    T = two('q', good, good); bad(T, j); T.do('end', me); T.ends[j][0].update(run=i, hash=hash_of([j, 'q'])); right += [T.do('where', {'run_id': i}, q) == no, T.do('active', send, q)['blocks_v1_runs'] == [{'run_id': i}], T.do('end', {'run_id': i}, q) == over_('cancelled', i)] # two damages: whose end it is never depends on who asks
    got['an end that stands apart and lies under the key of another run, or has a wrong value'] = all(right)
    # the rule for flows: if anything stored under a name, or naming it, has no partner or contradicts it, no new start and no new version of this name
    G = {**F, 'about': 'another version'}; X = {**F, 'about': 'something else'}; H_ = {**F, 'workflow_id': 'third-flow', 'about': 'another flow'}; f1, f2, f3, spare = (('sample-flow', v) for v in ('1.0.0', '2.0.0', '3.0.0', '0.9.0')); new = {**start, 'run_id': free}; pin = {'run_id': i}
    def shop(twin): # three versions, two of them with the same content; the run stands on the second
        T = One((G if twin == 1 else F, '1.0.0'), (F, '2.0.0'), (H_, '1.0.0'), piece=3); T.do('start', start); T.publish(G, '3.0.0'); return T
    right = {k: [] for k in ('lost', 'elsewhere', 'other', 'away')}
    def refuses(T, open_=True, back=()): # new start, new version, other content and the same content: all refused, nothing changed. `back`: what may be put back; then nothing contradicts, and the same content is still a yes
        was = repr((T.flows, T.marks)); r = [T.do('start', new) == no, free not in T.runs, T.do('copy', {'flow': 'sample-flow'}) == no, *(T.publish(f, v) is not None for f in (F, G, X) for v in ('0.5.0', '0.9.0', '1.0.0', '2.0.0', '3.0.0', '4.0.0') if (f, v) not in back and not (back and ('sample-flow', v) in T.marks and T.marks['sample-flow', v] == mark('sample-flow', v, f) and T.flows.get(('sample-flow', v)) == f))]
        return all(r + [repr((T.flows, T.marks)) == was, (T.do('where', pin).get('definition') == F['stages'][0]) if open_ else T.do('where', pin) == no, T.do('start', {**new, 'run_id': elsewhere, 'flow': 'third-flow'})['status'] == 200])
    for twin, k in itertools.product((0, 1), (f1, f2, f3)):
        f = (G if twin else F) if k is f1 else G if k is f3 else F; T = shop(twin); right['away'].append(T.do('start', new)['version'] == '3.0.0' and T.do('where', pin)['version'] == '2.0.0')
        T = shop(twin); del T.flows[k]; right['lost'] += [refuses(T, k is not f2, [(f, k[1])]), T.publish(f, k[1]) is None, T.do('start', new).get('version') == '3.0.0', T.do('where', pin)['definition'] == F['stages'][0]]
        T = shop(twin); del T.marks[k]; right['lost'].append(refuses(T)) # the run on it knows its definition by itself
        for to in (spare, f1, f2, f3):
            if to is k: continue
            for one_ in (False, True): # the definition alone, or its mark is lost too; where the same content stood already, only the run that is on it still says so
                if one_ and k is not f2 and shop(twin).flows.get(to) == f: continue
                T = shop(twin); T.flows[to] = T.flows.pop(k); one_ and T.marks.pop(k); good_ = T.flows.get(f2) == F; right['elsewhere'].append(refuses(T, good_, () if one_ else [(f, k[1])]))
            T = shop(twin); swap(T.marks, k, to) if to is not spare else T.marks.update({to: T.marks.pop(k)}); right['elsewhere'].append(refuses(T))
            if to is not spare and shop(twin).flows[k] != shop(twin).flows[to]: T = shop(twin); swap(T.flows, k, to); T.marks[k] = {**T.marks[k], 'hash': hash_of(T.flows[k])}; right['elsewhere'].append(refuses(T, T.flows[f2] == F)) # two damages: `k` looks right by itself, `to` says otherwise
        for x in ({'hash': mark('x', '1.0.0', X)['hash']}, {'version': '9.0.0'}): T = shop(twin); T.marks[k] = {**T.marks[k], **x}; right['other'].append(refuses(T))
        T = shop(twin); T.flows[k] = X; right['other'].append(refuses(T, k is not f2)); T = shop(twin); T.flows[k] = X; T.withdraw(*k); right['away'].append(refuses(T, k is not f2)) # withdrawing explains nothing away
        T = shop(twin); T.withdraw(*k); right['away'].append(T.do('start', new).get('version') == ('2.0.0' if k is f3 else '3.0.0'))
        T = shop(twin); del T.flows[k], T.marks[k]; right['away'].append(refuses(T, False) if k is f2 else T.do('start', new).get('version') == ('2.0.0' if k is f3 else '3.0.0')) # a run is on f2 and says that it was there; otherwise it is the limit: nothing is left to notice
    T = shop(1); T.withdraw(*f3); right['away'] += [T.publish(X, '3.0.0') == ('version_taken', '3.0.0'), T.publish(X, '4.0.0') is None]; T = shop(1); T.withdraw(*f3); del T.flows[f3]; right['away'] += [T.publish(G, '3.0.0') is None, T.do('start', new)['version'] == '2.0.0']; T = shop(1); T.withdraw(*f3); del T.flows[f3], T.marks[f3]; right['away'].append(refuses(T)) # a withdrawn number stays taken, and what is put back is still withdrawn
    T = shop(0); T.marks['third-flow', '1.0.0'] = {**T.marks['third-flow', '1.0.0'], 'flow': 'sample-flow'}; right['elsewhere'].append(all(T.do('start', {**new, 'flow': x}) == no for x in ('third-flow', 'sample-flow')) and T.do('where', pin)['status'] == 200)
    right['ended'] = []; right['out'] = []; right['kind'] = [] # after `end` a run still says that its version was there
    for hurt in (False, True): # hurt: the end stands apart, and the record was put right after it
        T = shop(1); r = T.runs[i]; T.runs[i] = {**r, 'number': 7} if hurt else r; hurt and T.do('end', pin); T.runs[i] = r; f, m = T.flows.pop(f2), T.marks.pop(f2)
        right['ended'] += [refuses(T, False), T.do('end', pin) == over_('cancelled', i), T.do('end', pin) == over_('cancelled', i), refuses(T, False), T.do('report', look) == no]; T.flows[f2] = f; T.marks[f2] = m; right['ended'] += [T.do('where', pin) == no if hurt else T.do('where', pin)['ended'] == 'cancelled', T.do('start', new)['status'] == 200, T.do('report', look) == no if hurt else T.do('report', look).get('ended') == 'cancelled']
    for k, to in itertools.product((f1, f2, f3), (None, f1, f2, f3, spare, ('third-flow', '1.0.0'))): # the withdrawal is lost, or lies at another version
        if to == k: continue
        T = shop(1); T.withdraw(*k); right['out'] += [T.do('start', new)['version'] != k[1], T.do('where', pin)['status'] == 200]; T = shop(1); T.withdraw(*k); T.withdrawn = {to} - {None}; right['out'] += [k in {(x['flow'], x['version']) for x in T.catalog()['withdrawn_versions']}, T.do('where', pin)['status'] == T.do('report', look)['status'] == 200, T.do('start', new) == no, all(T.publish(x, v) is not None for x in (F, G, X) for v in ('0.5.0', '4.0.0'))]
        T.withdraw(*k); right['out'].append((T.do('start', new) == no) == (to in (f1, f2, f3, spare))) # withdrawn once more: both places say it again, but what was moved still lies at the other version
    for k in (f1, f2, f3): # the same on the mark: it says so though nobody withdrew it, or doesn't say it any more
        for x in (False, True): T = shop(1); x or T.withdraw(*k); T.marks[k] = {**T.marks[k], 'withdrawn': x}; right['out'] += [T.do('start', new) == no, T.do('where', pin)['status'] == 200, k in {(x['flow'], x['version']) for x in T.catalog()['withdrawn_versions']}]
    for x in ([], {}, 'text', 7, 1.5, True, None, [F], {'workflow_id': []}, {'workflow_id': 'third-flow', 'stages': 7}): # a definition of another kind: only its own flow is damaged
        T = shop(1); T.do('start', {**new, 'flow': 'third-flow'}, q); T.flows['third-flow', '1.0.0'] = x; a = {**start, 'run_id': elsewhere}; w = {'run_id': free}
        right['kind'] += [ids(T.do('active', send)) == [i], T.do('where', pin)['status'] == T.do('start', a)['status'] == T.do('report', look)['status'] == 200, T.do('end', pin) == over_('cancelled', i), T.catalog()['workflows'] != [], T.do('start', {**a, 'run_id': j, 'flow': 'third-flow'}) == no, T.publish(H_, '1.0.0') is not None, T.do('active', send, q)['blocks_v1_runs'] == [w], T.do('where', w, q) == no, T.do('end', w, q) == over_('cancelled', free)]
        for k in ('taken', 'inputs', 'state', 'loops'): # the same in a record, also with a note that agrees
            for agrees in (False, True):
                T = shop(1); T.do('start', {**new, 'flow': 'third-flow'}, q); was = T.runs[free]; T.runs[free] = {**was, k: x}
                if exact(x) == exact(was[k]): continue
                if agrees: T.notes[free] = note(free, T.runs[free])
                right['kind'] += [T.do('active', send, q)['blocks_v1_runs'] == [w], T.do('where', w, q) == no, T.do('start', {**new, 'flow': 'third-flow'}, q) == no, T.do('end', w, q) == over_('cancelled', free), ids(T.do('active', send)) == [i], T.do('start', a)['status'] == T.do('where', pin)['status'] == 200, T.do('end', pin) == over_('cancelled', i)]
    got['a version that is damaged after its run was ended, or before'] = all(right['ended']); got['a withdrawal that is lost, moved or changed in one of its two places'] = all(right['out']); got['a definition, or something in a record, that is JSON of another kind'] = all(right['kind'])
    # an end that is there, and nobody can tell whose it is: it isn't lost, every run it names is damaged
    held = []
    for hit in ({'run': free}, {'hash': '0' * 64}, {'person': 'x', 'hash': hash_of([free, 'x']), 'run': j}): # moved to i, and one more place is wrong
        T = two('q', good, good); r = T.runs[j]; bad(T, j); T.do('end', me); T.runs[j] = r; T.ends[i] = ({**T.ends.pop(j)[0], **hit},); was = kept(T); hurt = 'run' not in hit or hit['run'] == free
        held += [T.do(w, m) == no for w, m in asked(good)] + [T.do('where', {'run_id': i}, q) == no, kept(T) == was, T.do('end', me) == T.do('end', me) == over_('cancelled'), T.runs[j]['ended'] == 'cancelled', T.do('report', late) == no]
        T.ends = {}; held += [T.do('where', me).get('ended') == T.do('report', asked(good)[2][1]).get('ended') == 'cancelled', T.do('where', {'run_id': i}, q)['status'] == 200] # put right
    got['an end that is there, and nobody can tell whose it is'] = all(held)
    # a record names the hash of the definition its run was started on
    held = []; one_, two_ = {'run_id': i}, {'run_id': j}
    for hit in (lambda T: (T.flows.update({f2: X}), T.marks.update({f2: mark(*f2, X)})), lambda T: (T.flows.pop(f2), T.marks.update({f2: mark(*f2, X)})), lambda T: T.flows.update({f2: X}), lambda T: (T.flows.pop(f2), T.marks.pop(f2))):
        T = shop(1); lay(T, j, {**T.runs[i], 'person': 'q'}); T.do('report', look); hit(T); held += [refuses(T, False), T.publish(X, '2.0.0') is not None, T.publish(F, '2.0.0') is not None or T.marks[f2] == mark(*f2, F), T.do('where', two_, q) == (no if T.flows.get(f2) != F else T.do('where', two_, q)), T.do('end', two_, q) == over_('cancelled')]
    T = shop(1); r = T.runs[i]; T.runs[i] = {**r, 'hash': hash_of(X)}; held += [T.do('where', one_) == no, T.do('start', new)['status'] == 200]; T.notes[i] = note(i, T.runs[i]); held += [T.do('where', one_) == no, T.do('start', new) != no, T.do('start', {**new, 'run_id': elsewhere}) == no]
    got["a definition that isn't the one a run was started on"] = all(held)
    # an id is free only if nothing names it: the same door for `start` and for the one report of a step alone
    held = []; alone = {'run_id': free, 'computer': start['computer'], 'flow': 'read-project', 'version': '1.0.0', 'block': P['stages'][0]['stage_id'], 'number': 1, 'result': P['stages'][0]['options'][0], 'state': {}}
    for hit in ({}, {'run': i}, {'hash': '0' * 64}, {'person': 'q'}, {'person': 'q', 'run': i}):
        for at_, gone in ((free, False), (j, True)): # the end lies alone under an id nobody has used; or it is all that is left of its run
            T = One((F, '2.0.0'), (P, '1.0.0'), piece=3); lay(T, j, good); bad(T, j); T.do('end', me); T.ends[at_] = ({**T.ends.pop(j)[0], **hit},); gone and (T.runs.clear(), T.notes.clear()); was = kept(T); sure_ = gone and not hit
            for x in ('p', 'q', 'r'): y = Who(x, True); want = un if sure_ and x != 'p' else no; held += [T.do('start', {**start, 'run_id': at_}, y) == want, T.do('report', {**alone, 'run_id': at_}, y) == want, kept(T) == was]
    T = One((F, '2.0.0'), (P, '1.0.0'), piece=3); T.ends[j] = ({'run': i, 'person': 'x', 'hash': hash_of([free, 'p'])},); held += [T.do('start', new) == T.do('report', alone) == no, T.do('start', new, q)['status'] == 200]; T.runs.clear(); T.notes.clear(); held += [T.do('report', alone, q).get('ended') == P['stages'][0]['routes'][alone['result']]['end']]
    got['a new run under an id that something stored still names'] = all(held)
    # a value that JSON allows and that can't be written, copied or compared, or that no database keeps
    held = []; nest = []
    for _ in range(5000): nest = [nest]
    for x in (10 ** 5000, -10 ** 5000, nest, {'x': nest}, float('inf'), 'a\ud800', 'a\0', {'a\ud800': 10 ** 5000}):
        T = shop(1); T.do('start', {**new, 'flow': 'third-flow'}, q); a = {**start, 'run_id': elsewhere}; w = {'run_id': free}; T.flows['third-flow', '1.0.0'] = {**H_, 'about': x}
        held += [ids(T.do('active', send)) == [i], T.do('where', pin)['status'] == T.do('start', a)['status'] == T.do('report', look)['status'] == 200, T.do('end', pin) == over_('cancelled', i), T.catalog()['workflows'] != [], T.do('where', w, q) == T.do('start', {**a, 'run_id': j, 'flow': 'third-flow'}) == no, T.do('active', send, q)['blocks_v1_runs'] == [w], T.do('end', w, q) == over_('cancelled', free)]
        T = shop(1); T.flows[f1] = {**G, 'title': x}; held += [T.do('where', pin)['status'] == T.do('report', look)['status'] == 200, ids(T.do('active', send)) == [i], T.do('start', new) == no, T.publish(G, '1.0.0') is not None, T.do('end', pin) == over_('cancelled', i)] # another version of the same flow
        for k in ('taken', 'inputs', 'state', 'loops'):
            T = shop(1); T.do('start', {**new, 'flow': 'third-flow'}, q); T.runs[free] = {**T.runs[free], k: {'x': x} if k != 'taken' else [['look', 'ready', x]]}; held += [ids(T.do('active', send)) == [i], T.do('where', w, q) == no, T.do('active', send, q)['blocks_v1_runs'] == [w], T.do('end', w, q) == over_('cancelled', free), T.do('end', pin) == over_('cancelled', i)]
        T = shop(1); was = repr(T.store); held += [(T.publish({**F, 'about': x}, '4.0.0') or [0])[0] == 'wrong_type', T.do('start', {**new, 'inputs': {'x': x}})['status'] == 400, all(T.do('report', {**look, 'state': y})['status'] in (400, 409) for y in ({'x': x}, {**look['state'], 'x': x}, {k: x for k in look['state']})), T.do('start', {**start, 'inputs': {'x': x}}).get('code') == 'run_id_taken', repr(T.store) == was]
    got["a stored value that can't be read, written or kept"] = all(held)
    # a late report while the run is still damaged, and after it was put right
    held = []; first_ = {**told, **{k: look[k] for k in ('version', 'block', 'number', 'result', 'state')}}
    T = two('q', good, good); bad(T, j); r = T.do('end', me); held += [r == over_('cancelled'), T.do('report', first_) == no, me not in T.do('active', send)['blocks_v1_runs']]; lay(T, j, {**good, 'ended': 'cancelled'}); held.append(T.do('report', first_).get('ended') == 'cancelled') # its end stood apart; whoever puts the record right writes it in there and takes the entry out
    T = two('q', good, good); f = T.flows.pop(f2); held += [T.do('end', me) == over_('cancelled'), T.runs[j]['ended'] == 'cancelled', T.do('report', first_) == no]; T.flows[f2] = f; held.append(T.do('report', first_).get('ended') == 'cancelled') # its definition is lost
    T = two('q', good, good); bad(T, i); T.do('end', {'run_id': i}, q); T.ends[j] = T.ends.pop(i); held += [T.do('end', me) == over_('cancelled'), T.runs[j]['ended'] == 'cancelled', T.do('report', first_) == no]; T.ends[i] = T.ends.pop(j); held.append(T.do('report', first_).get('ended') == 'cancelled') # the end of another run lies under its key
    got['a late report while the run is still damaged, and after the repair'] = all(held)
    # a record that was stored as JSON and read again is the same record, after one report and after many
    T = One(({**get('valid/outer-limit.json'), 'workflow_id': 'around'}, '1.0.0'), piece=3); L_ = json.loads(json.dumps(get('valid/outer-limit.json'))); L_['workflow_id'] = 'long'; key_ = next(iter(L_['settings'])); L_['settings'][key_].update(default=8, max=8); again = [T.publish(L_, '1.0.0') is None]; m = {**start, 'flow': 'long', 'inputs': {}}; a = T.do('start', m); seen = 0
    while 'block' in a:
        T.store = {**T.store, **{x: json.loads(json.dumps(T.store[x])) for x in ('runs', 'notes')}}; again += [T.do('where', {'run_id': i}) == a, ids(T.do('active', send)) == [i]]
        if a['number'] > 1: again += [T.do('report', b_) == a, T.do('report', {**b_, 'result': 'stopped'}).get('code') == 'already_answered']
        b_ = {**{k: m[k] for k in ('run_id', 'computer', 'flow')}, 'version': '1.0.0', 'block': a['block'], 'number': a['number'], 'result': 'not_good' if a['block'] == 'check' else 'written', 'state': {}}; a = T.do('report', b_); seen += 1
    got['a record that is stored as JSON and read again'] = all(again) and seen > 10 and a['status'] == 200
    got['a version whose definition or mark is lost'] = all(right['lost']); got['a definition or a mark that stands under another version or another flow'] = all(right['elsewhere']); got['a definition or a mark with a wrong value'] = all(right['other']); got['control: whole, withdrawn, or gone without a trace'] = all(right['away'])
    # published when the checker was less strict: nobody asks today's checker again
    g = globals(); now = check; loose = json.loads(json.dumps(F).replace('"done_when": "document"', '"done_when": "all tests pass"')); loose = loose if loose != F else {**F, 'was_allowed': True}; g['check'] = lambda f, piece: []; T = One((loose, '2.0.0'), piece=3); g['check'] = now
    a = T.do('start', start); b = T.do('report', look); got['a flow that was published under an older rule of the checker'] = now(loose, 3) != [] and a['status'] == b['status'] == T.do('where', {'run_id': i})['status'] == T.do('start', {**start, 'run_id': j})['status'] == 200 and len(T.catalog()['workflows']) == 1 and One(piece=3).publish(loose, '2.0.0') is not None
    # a write that breaks off: the second of the two things can't be written
    class Full(dict):
        def __iter__(d): return super().__iter__() if not d.of.full else 1 / 0
        def keys(d): return super().keys() if not d.of.full else 1 / 0
        def __setitem__(d, k, v): return super().__setitem__(k, v) if not d.of.full else 1 / 0
    class Door: # the disk is full from the moment something is written
        full = False
        def __enter__(d): d.full = d.armed
        def __exit__(d, *x): d.full = False
    odd = []; every_ = 'flows', 'marks', 'runs', 'notes', 'ends'
    for second in every_:
        for w in ((lambda T: T.publish(G, '2.1.0')), (lambda T: T.do('start', new)), (lambda T: T.do('report', look)), (lambda T: T.do('end', pin)), (lambda T: T.do('end', me))):
            T = One((F, '2.0.0'), piece=3); T.do('start', start); lay(T, j, good); T.runs[j] = {**good, 'number': 7}; T.door = d = Door(); d.armed = False; x = Full(getattr(T, second)); x.of = d; setattr(T, second, x); before = [repr(dict.copy(getattr(T, k))) for k in every_]; d.armed = True; lock_ = T.lock; T.lock = lambda run: contextlib.nullcontext()
            try: w(T); broke = False
            except ZeroDivisionError: broke = True
            d.armed = False; T.lock = lock_; after_ = [repr(dict.copy(getattr(T, k))) for k in every_]; odd += [not broke or before == after_, T.do('start', {**new, 'run_id': elsewhere})['status'] == T.do('where', pin)['status'] == 200]; broke and odd.append('broke')
    # a list and a start that are read while somebody writes: a healthy thing is never seen half written
    T = One((F, '2.0.0'), piece=3); T.do('start', start); stop_ = threading.Event(); half_seen = []
    def watch():
        while not stop_.is_set(): a = T.do('active', send); b = T.do('start', new); half_seen.append(any(len(x) == 1 for x in a.get('blocks_v1_runs', [{}])) or b['status'] != 200)
    w_ = threading.Thread(target=watch); w_.start(); [(T.do('start', {**start, 'run_id': f'00000000-0000-4000-8000-{k:012d}'}), T.do('end', {'run_id': f'00000000-0000-4000-8000-{k:012d}'}), T.publish({**F, 'about': str(k)}, f'3.{k}.0')) for k in range(1000, 1025)]; stop_.set(); w_.join(20)
    got['a flow and what is written down about it, or a run and its note, are one write and are read in one go'] = all(odd) and odd.count('broke') == 9 and len(half_seen) > 1 and not any(half_seen)
    S = opened()
    see('the list of open runs: every case is played', set(got) == {c['name'] for c in L['server_cases']}, set(got) ^ {c['name'] for c in L['server_cases']}); [see('open runs: ' + k, v) for k, v in got.items()]
    # two messages at once
    class Slow(One): # `save` is reached, and before it writes, `then` happens once
        then = None; safe = True
        def save(s, t, *more, **new):
            now, s.then = s.then, None
            if now: now()
            return super().save(t if s.safe else s.store, *more, **new)
    def serial(S, c): return {k: v for k, v in S.do('where', {'run_id': start['run_id']}).items() if k in ('ended', 'block', 'number')}
    def fine(c, S, a, others):
        now = serial(S, c); refused = [x['code'] for x in [a, *others] if x['status'] != 200]
        return any(all(now.get(k) == v for k, v in w.items()) for w in c['at_the_end']) and refused == ([c['one_is_refused']] if 'one_is_refused' in c else []) and all(x.get('number', 0) <= now['number'] for x in [a, *others])
    unsafe = []
    for c in get('messages/two-at-once.json')['cases']:
        def begun(safe=True, free=False):
            S = Slow((F, '2.0.0'), piece=3); [S.do(x['message'], x['send']) for x in c['before']]; S.safe = safe
            if free: S.lock = lambda run: threading.RLock() # a server that forgot the lock
            return S
        S = begun(); others = []; came = threading.Event(); later = threading.Thread(target=lambda: others.extend(S.do(x['message'], x['send']) for x in c['meanwhile'])); early = []
        def then(): later.start(); came.wait(.05); early.extend(others)
        S.then = then; a = S.do(c['first']['message'], c['first']['send']); later.join(5); see('two at once: ' + c['name'], fine(c, S, a, others) and not early and len(others) == len(c['meanwhile']), a.get('code'), serial(S, c))
        for safe in (True, False): # without the lock `save` still notices; without both the case has to fail
            S = begun(safe, True); others = []; S.then = lambda: others.extend(S.do(x['message'], x['send']) for x in c['meanwhile']); a = S.do(c['first']['message'], c['first']['send'])
            if safe: see('two at once, only `save` notices: ' + c['name'], fine(c, S, a, others), a, serial(S, c))
            else: unsafe.append(fine(c, S, a, others))
    see('a server without lock and without the look in `save` fails at three of them', unsafe.count(False) == 3, unsafe)
    # two people at once: who asks is fixed before a message waits or reads
    class Hooked(One): # `then` happens once, right after a message got its turn, or while the list is read
        then = None; shared = None
        def meet(s): t, s.then = s.then, None; t and t()
        def lock(s, run): s.meet(); return super().lock(run)
        def do(s, what, m, who): # the unsafe one keeps who asks in one place for all
            if s.shared is None: return Server.do(s, what, m, who)
            s.shared.person, s.shared.pays = who; return Server.do(s, what, m, s.shared)
    class Runs(dict):
        def __iter__(d): d.of.meet(); return super().__iter__()
    class Shared: pass
    def both(c, unsafe):
        S = Hooked((F, '2.0.0'), piece=3); send = lambda x: S.do(x['message'], x['send'], Who(x['person'], 'subscription' not in x.get('given', ''))); [send(x) for x in c['before']]; got = []; S.runs = Runs(S.runs); S.runs.of = S # the list is read while others write
        if unsafe: S.shared = Shared()
        S.then = lambda: got.extend(send(x) for x in c['meanwhile']); first = send(c['first']); S.shared = None; short = lambda a: {**a, 'runs': [x['run_id'] for x in a.get('blocks_v1_runs', [])]}
        return all(short(a).get(k) == v for x, a in zip([c['first'], *c['meanwhile']], [first, *got], strict=True) for k, v in x['expect'].items()) and all(short(S.do('active', L['send'], Who(p, True)))['runs'] == ids for p, ids in c['open_at_the_end'].items())
    people = get('messages/two-at-once.json')['two_people']
    for c in people: see('two people at once: ' + c['name'], both(c, False))
    see('a server that keeps in one place who asks fails at every one of them', not any(both(c, True) for c in people), [c['name'] for c in people if both(c, True)])
    S = opened(); [S.do(w, {'run_id': f'00000000-0000-4000-8000-{k:012d}'}) for k in range(200) for w in ('where', 'end')]; S.do('where', {'run_id': start['run_id']}); see('no lock stays, neither for a run nobody knows nor for another', not S.locks, len(S.locks))
    S = opened(); a = S.do('where', {'run_id': start['run_id']}); a['definition']['title'] = 'changed'; a['state'].clear(); see('an answer is a copy: whoever changes it changes nothing here', S.do('where', {'run_id': start['run_id']}) != a and 'title' not in S.flows['sample-flow', '2.0.0']['stages'][1])
    f = {**get('cases/r4-option-named-like-a-field.json')['flow']}; one, two = (handed(f, b) for b in f['stages']); see('a block gets only its own settings and texts, whatever its options are called', not one['settings'] and not one['texts'] and two['settings'] and two['texts'])
    big = {**F, 'about': json.loads('[' * 900 + ']' * 900)}; S = One(piece=3); see('not published: something nested without end', (S.publish(big, '1.0.0') or [0])[0] == 'wrong_type' and not S.flows)
    # what is never published
    for name, f, code in (('a flow in an older version of the form', {k: v for k, v in F.items() if k != 'form_version'}, 'other_form_version'), ('a counter without a name', {**F, 'stages': [{**F['stages'][0], 'routes': {**F['stages'][0]['routes'], 'ready': {'goto': 'link', 'loop': '', 'else': 'next'}}}, *F['stages'][1:]]}, 'wrong_type'), ('no flow at all', [], 'wrong_type')): S = One(piece=3); see('not published: ' + name, (S.publish(f, '1.0.0') or [None])[0] == code and not S.flows, S.publish(f, '1.0.0'))
    N = {k: v for k, v in get('valid/outer-limit.json').items() if k != 'workflow_id'}; S = One(piece=3); see('not published: a flow without its name', S.publish(N, '1.0.0') == ('missing_field', 'workflow_id') and not S.flows); see('not published: a version that is no version', all((S.publish(F, v) or [0])[0] == 'bad_version' for v in ('new', '1.0', '1.0.0-x', '01.0.0', '', None, 1)) and not S.flows)
    S = One((F, '2.0.0'), piece=3); G = {**F, 'about': 'something else'}; see('a version never changes', S.publish(G, '2.0.0') == ('version_taken', '2.0.0') and S.publish(F, '2.0.0') is None and S.flows['sample-flow', '2.0.0'] == F)
    S = opened(); put_flow(S, {k: v for k, v in F.items() if k != 'form_version'}, '2.0.0'); lay(S, start['run_id'], S.runs[start['run_id']]) # an older thing stands in the store, and a run was started on it
    see('an older flow in the store is never handed out: `start`, `where`, `report`', all(S.do(w, m).get('code') == 'other_form_version' for w, m in (('start', start), ('where', {'run_id': start['run_id']}), ('report', M['report']['send'])))); see('it is not in the list of flows', all(x['flow'] != 'sample-flow' for x in S.catalog()['workflows'])); see('and the run can still be ended', S.do('end', {'run_id': start['run_id']}).get('ended') == 'cancelled' and S.do('where', {'run_id': start['run_id']}).get('ended') == 'cancelled')
    S = One((P, '1.0.0'), piece=3); S.publish({**F, 'workflow_id': 'read-project'}, '2.0.0'); one = {**{k: start[k] for k in ('run_id', 'computer')}, 'flow': 'read-project', 'number': 1, 'state': {}}
    see('a late report of an unknown run: only for a version with one block', all(S.do('report', {**one, 'version': '2.0.0', 'block': 'look', 'result': r}).get('code') == 'unknown_run' for r in ('ready', 'stopped')) and not S.runs); S.withdraw('read-project', '1.0.0'); see('the list names what was withdrawn', S.catalog()['withdrawn_versions'] == [{'flow': 'read-project', 'version': '1.0.0'}])
    done = lambda f: ends_as_done(f, f['stages'][-1]); see('a result that can end the run is named, whatever `says_done` says', done(get('valid/outer-limit.json')) == ['written'] == done({**get('valid/outer-limit.json'), 'says_done': []}))
    L = One(({**get('valid/outer-limit.json')}, '1.0.0'), piece=3); a = L.do('start', {**start, 'flow': 'outer-limit', 'inputs': {}}); seen = []
    while 'block' in a and a['block'] != 'short': seen.append((a['block'], a['at_limit'])); a = L.do('report', {**{k: start[k] for k in ('run_id', 'computer')}, 'flow': 'outer-limit', 'version': '1.0.0', 'block': a['block'], 'number': a['number'], 'result': 'not_good' if a['block'] == 'check' else 'written', 'state': {}})
    see('`at_limit` says it before the used-up way is taken', seen == [('write', []), ('check', [])] * 3 + [('write', []), ('check', ['rounds'])], seen)
    see('not published: a flow of a later piece', One(piece=1).publish(F, '1.0.0')[0] == 'not_built_yet')
    S = One((F, '1.0.0'), (F, '1.1.0'), piece=3); S.withdraw('sample-flow', '1.1.0'); see('a withdrawn newest version is not started', S.do('start', start)['version'] == '1.0.0')
    three = One(({**get('valid/outer-limit.json')}, '1.0.0'), piece=3); m = {**start, 'flow': 'outer-limit', 'inputs': {}}; a = three.do('start', m); seen = []
    while 'block' in a: seen.append(a['block']); a = three.do('report', {**{k: m[k] for k in ('run_id', 'computer', 'flow')}, 'version': '1.0.0', 'block': a['block'], 'number': a['number'], 'result': 'not_good' if a['block'] == 'check' else 'written', 'state': {}})
    see('a limit of 3: the way is taken three times, the fourth time `else`', seen == ['write', 'check'] * 4 + ['short'], seen)
    for p in sorted(os.listdir(H + '/valid')): # nothing the app needs is missing in what it gets with a block, and the results that end the run as done are right
        f = get('valid/' + p); right = True
        for b in f['stages']:
            g = handed(f, b); all_ = [b['inside'], g['parts']]; right &= set(g['app_parts'].values()) | (named(all_) - {'none', 'beside'}) == set(g['parts']) and named(all_, 'question') == set(g['texts']) and named(all_, 'setting') == set(g['settings']) and STOP not in g['ends_as_done'] and g['form_version'] == VERSION
        see('every part, text and setting comes along: ' + p, right)
    # thousands of messages, right and wrong ones: nothing raises, a refusal changes nothing, and what is kept is what was answered
    R = random.Random(4); raised = half = sent = finished = 0
    for p in sorted(os.listdir(H + '/valid')):
        f = {**get('valid/' + p), 'workflow_id': 'a-flow'}; S = One((f, '1.0.0'), piece=3); fields = {b['stage_id']: b['state'] for b in f['stages']}
        value = lambda d: R.choice([True, False]) if d['type'] == 'bool' else R.randint(d['min'], d['max']) if d['type'] == 'number' else R.choice(d['values']) if d['type'] == 'word' else None
        for run in range(12):
            m = {'run_id': f'00000000-0000-4000-8000-{run:012d}', 'computer': start['computer'], 'flow': 'a-flow', 'inputs': {n: value(d) for n, d in f.get('inputs', {}).items()}}; what = 'start'; a = None
            for _ in range(40):
                junk = R.random() < .4; q = dict(m)
                if junk: k = R.choice(list(q)); q[k] = R.choice([None, 0, -1, 1, True, '', 'x', [], {}, {'x': 1}, 1.5, [[]], start['run_id'], q[k], 'stopped', 10 ** 30])
                before = kept(S); sent += 1
                try: got = S.do(what, q)
                except Exception as e: raised += 1; print('BAD raised', p, what, q, type(e).__name__, e); break
                if got['status'] != 200: half += kept(S) != before
                else: half += any(S.at(S.store, got['run_id'], S.runs[got['run_id']])[k] != got[k] for k in ('number', 'state', 'version')) if 'run_id' in got else 0
                a = S.do('where', {'run_id': m['run_id']})
                if 'ended' in a: finished += 1; break
                if a['status'] != 200:
                    if len(f['stages']) > 1: continue
                    b = f['stages'][0]; o = R.choice(b['options']); what = 'report'; m = {**{k: m[k] for k in ('run_id', 'computer', 'flow')}, 'version': '1.0.0', 'block': b['stage_id'], 'number': 1, 'result': o, 'state': {}}; continue
                o = R.choice([x for x in a['definition']['options'] if x != STOP] * 3 + [STOP]); what = 'report'; m = {**{k: m[k] for k in ('run_id', 'computer', 'flow')}, 'version': '1.0.0', 'block': a['block'], 'number': a['number'], 'result': o, 'state': {} if o == STOP else {n: value(d) for n, d in fields[a['block']].items()}}
    see(f'{sent} messages, {finished} runs to their end: nothing raised, nothing half saved', not raised and not half and finished > 100, raised, half)
    print(n, 'checked,', wrong, 'wrong'); sys.exit(bool(wrong))

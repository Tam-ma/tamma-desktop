#!/usr/bin/env python3
"""First pass of the checker: the strict shape of a file. It knows for every object which fields are allowed, of which type, and for which
kind of step. Only a file that passes it reaches the second pass (`check.py`). It never raises, whatever the file holds."""
import json, os, re
FORM = 'blocks.v1'; VERSION = '4.0'; DONE_WHEN = ('document',) # what the app itself looks at when a step says it is done
_L = json.load(open(os.environ.get('BLOCKS_ACTIONS') or os.path.join(os.path.dirname(os.path.abspath(__file__)), 'actions.json'))) # another list can be named, so a private one never has to be copied here
ACTIONS = _L['actions']; LISTS = _L['lists']; KEYS = _L['keys']; WORK = _L['kinds_of_work']; FACTS = _L['project_facts']; PLACES = _L['card_places']; TOOLS = _L['tools']; WAITS = _L['waits']
NAME = re.compile(r'[a-z][a-z0-9_]{0,63}\Z'); KEY = re.compile(r'(?=.{1,64}\Z)[a-z][a-z0-9_]*(\.[a-z0-9_]+)*\Z'); COUNTER = re.compile(r'[a-z][a-z0-9_]{0,63}(\.[a-z][a-z0-9_]{0,63})?\Z')
UUID = re.compile(r'[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\Z'); DEEP = 40 # so many ways inside one another, and so many parts
TYPES = {'bool': set(), 'number': {'min', 'max'}, 'word': {'values'}, 'id': {'of'}}
MISSING = {'on_message': 'no_way_for_a_message', 'says_done': 'bad_says_done', 'state': 'state_missing', 'inside': 'nothing_inside', 'allowed_tools': 'no_tools_named', 'work': 'bad_work', 'who': 'who_missing', 'no': 'no_way_for_no', 'handover': 'no_way_to_the_person', 'means': 'choice_without_meaning', 'question': 'text_missing', 'action_key': 'action_key_missing', 'changed': 'action_needs_changed', 'form': 'wrong_form', 'form_version': 'other_form_version', 'empty': 'nothing_for_an_empty_list', 'check': 'bad_check'}
def whole(v): return type(v) is int
def is_name(v): return type(v) is str and bool(NAME.match(v))
def fits(d, v):
    t = d['type']
    if t == 'bool': return type(v) is bool
    if t == 'number': return whole(v) and d['min'] <= v <= d['max']
    if t == 'word': return type(v) is str and v in d['values']
    return v is None or (type(v) is str and bool(UUID.match(v)))
def why_refused(fields, sent):
    """the check of a `state` or of `inputs` as they arrive; engine and app do the same (messages/state-values.json)"""
    if type(sent) is not dict: return 'invalid_state'
    if set(sent) - set(fields): return 'unknown_field'
    return None if set(sent) == set(fields) and all(fits(fields[k], v) for k, v in sent.items()) else 'invalid_state'
def keys(s): return s['action_keys'] if 'action_keys' in s else [s['action_key']] if 'action_key' in s else []
def tools(s): # the tools of a step, whether they are one list or one list for each part of its work
    t = s.get('allowed_tools', []); return t if type(t) is list else list(dict.fromkeys(x for v in t.values() for x in v))
def odd(x):
    """the first value in it that not every database and program keeps as it is: a number over 32 bit or none at all, a text with a zero byte or half a character"""
    todo = [x]
    while todo:
        y = todo.pop()
        if type(y) in (dict, list): todo += [*y, *y.values()] if type(y) is dict else y
        elif type(y) is str and ('\0' in y or any('\ud800' <= c <= '\udfff' for c in y)): return 'a text'
        elif type(y) in (int, float) and not -2**31 <= y < 2**31: return 'a number'
def shape(spec):
    """[(code, where)]: everything that hasn't the shape of the form"""
    bad = []
    def no(code, where): bad.append((code, where))
    # the small types. Each looks at one value and says what is wrong with it.
    def name(v, at):
        if type(v) is not str: no('wrong_type', f'{at}: a name'); return
        if not NAME.match(v): no('bad_name', f'{at}: {v[:40]!r}')
    def text(v, at):
        if type(v) is not str or not v.strip(): no('wrong_type', f'{at}: a text')
    def done(v, at):
        if type(v) is not str or not v.strip(): no('wrong_type', f'{at}: a word')
        elif v not in DONE_WHEN: no('bad_done_when', f'{at}: {v[:40]!r}')
    def key(v, at):
        if type(v) is not str or not KEY.match(v): no('wrong_type', f'{at}: an action key')
    def counter(v, at):
        if type(v) is not str or not COUNTER.match(v): no('wrong_type', f'{at}: the name of a counter')
    def one_of(*words): return lambda v, at: None if type(v) is str and v in words else no('wrong_type', f'{at}: one of {", ".join(words)}')
    def many(t, least=1):
        def look(v, at):
            if type(v) is not list or len(v) < least: no('wrong_type', f'{at}: a list with at least {least}'); return
            for x in v: t(x, at)
            if len({json.dumps(x, sort_keys=True, default=str) for x in v}) != len(v): no('named_twice', at)
        return look
    def named(t, least=0):
        def look(v, at):
            if type(v) is not dict or len(v) < least: no('wrong_type', f'{at}: names with their values'); return
            for k, x in v.items(): name(k, at); t(x, f'{at}/{k}')
        return look
    def either(is_first, a, b): return lambda v, at: (a if is_first(v) else b)(v, at)
    def thing(need, may=None):
        def look(v, at):
            if type(v) is not dict: no('wrong_type', f'{at}: an object'); return
            for k in v:
                if k not in need and k not in (may or {}): no('unknown_field', f'{at}: {k}')
            for k in need:
                if k not in v: no(MISSING.get(k, 'missing_field'), f'{at}: {k}')
            for k, t in {**need, **(may or {})}.items():
                if k in v: t(v[k], f'{at}.{k}')
        return look
    # a way on
    def value(v, at):
        if type(v) in (bool, int): return
        if type(v) is str: name(v, at); return
        if type(v) is not dict or len(v) != 1 or next(iter(v)) not in ('input', 'run', 'count'): no('bad_value', at); return
        name(next(iter(v.values())), at)
    def test(outer):
        def look(v, at):
            if type(v) is not dict: no('bad_test', at); return
            if set(v) == {'any'} and not outer: one_of('yes')(v['any'], at); return
            if set(v) == {'setting', 'is'} and not outer: name(v['setting'], at); name(v['is'], at); return
            if set(v) == {'field', 'is'} and (type(v['is']) in (bool, int) or is_name(v['is'])) or set(v) == {'field', 'at_least'} and whole(v['at_least']): name(v['field'], at); return
            no('bad_test', at)
        return look
    def way(outer):
        def look(v, at, deep=0):
            again = lambda x, y: look(x, y, deep + 1)
            if deep > DEEP: no('bad_way', f'{at}: too deep'); return
            if v == 'next' and type(v) is str: return
            if type(v) is not dict: no('bad_way', at); return
            if 'if' in v: thing({'if': test(outer), 'then': again, 'else': again})(v, at); return
            if ('goto' in v) == ('end' in v): no('bad_way', at); return
            may = {'loop': counter, 'else': again, 'reset': many(counter)}
            if not outer: may.update(set=named(value, 1), outside=again)
            if 'end' in v and not outer: may['because'] = name
            thing({'goto' if 'goto' in v else 'end': name}, may)(v, at)
            if 'loop' in v and 'else' not in v: no('loop_without_else', at)
            if 'else' in v and 'loop' not in v: no('bad_way', f'{at}: `else` without a limit or a test')
            counts = type(v.get('set')) is dict and any(type(x) is dict and 'count' in x for x in v['set'].values())
            if counts != ('outside' in v): no('count_without_way', at)
        return look
    limit = lambda v, at: thing({'setting': name})(v, at) if type(v) is not dict or 'list' not in v else thing({'list': name})(v, at)
    counters = lambda outer: named(thing({'max': limit}, {} if outer else {'state': name}))
    tool = text
    def place(v, at): # a step, or `block/step`: each half is a name
        for x in v.split('/', 1) if type(v) is str else [v]: name(x, at)
    said = {'stage_id': name, 'options': many(name)}; free = {'title': text, 'brief': text}
    ask_words = one_of('may_stay_empty', 'must_be_filled')
    meaning = either(lambda v: type(v) is dict, thing({'action_key': key}), one_of('goes_on', 'goes_back'))
    list_from = lambda v, at: thing({'setting': name})(v, at) if type(v) is not dict or 'result' not in v else thing({'result': name})(v, at)
    two_keys = many(key, 2); check = thing({'good': name, 'not_good': name}); allowed = either(lambda v: type(v) is dict, named(many(tool, 0), 2), many(tool, 0))
    KIND = { # for each kind of step: the fields it must have and the ones it may have
        'task': ({'work': text, 'allowed_tools': allowed}, {'role': name, 'recommended_tier': text, 'acceptance_checks': many(text), 'reads': many(place), 'done_when': done, 'uses': many(text), 'partly': many(name, 0), 'reads_state': many(name), 'actions': many(name), 'of': name, 'on_failed': name, 'without_it': way(False), 'reviewer': thing({'not_the_author_of': many(name)}, {'not_answered_in': name, 'role': name}), 'check': check}),
        'do': ({'actions': many(name)}, {'of': name, 'needs': named(name, 1)}),
        'look': ({}, {'allowed_tools': many(tool, 0), 'reads': many(place), 'reads_state': many(name), 'progress': name, 'main_moved': name, 'waits_for': name, 'on_failed': name, 'without_it': way(False), 'check': check}),
        'record': ({}, {'reads': many(place), 'on_failed': name, 'without_it': way(False)}),
        'next': ({'list': name}, {'from': name}), 'news': ({'for': many(name)}, {}),
        'action': ({'action_key': key, 'changed': name}, {'needs': named(name, 1)}),
        'person': ({'who': name, 'question': name, 'no': name}, {'action_key': key, 'action_keys': two_keys, 'takes_words': named(ask_words, 1), 'reads': many(place), 'opens': named(many(name), 1), 'entry_of': name, 'lines': thing({'list': name, 'words': thing({'yes': name, 'no': name, 'later': name})}, {'action': name})}),
        'by_level': ({'who': name, 'question': name, 'no': name, 'action_key': key}, {'yes': name, 'takes_words': named(ask_words, 1), 'reads': many(place)}),
        'orchestrator': ({'who': name, 'question': name, 'handover': name, 'means': named(meaning)}, {'reads': many(place)}),
        'part': ({'part': name}, {}), 'each': ({'part': name, 'for_each': list_from, 'join': many(name), 'empty': name}, {})}
    def step(v, at):
        if type(v) is not dict: no('wrong_type', f'{at}: a step'); return
        at = f"{at}/{v['stage_id']}" if type(v.get('stage_id')) is str else at
        if ('part' in v) == ('kind' in v): no('kind_or_part', at); return
        k = v.get('kind') if 'kind' in v else 'each' if {'for_each', 'join', 'empty'} & set(v) else 'part'
        if 'kind' in v and (type(k) is not str or k not in ('task', 'do', 'ask', 'look', 'record', 'next', 'news', 'action')): no('unknown_kind', at); return
        if k == 'ask':
            k = v.get('who')
            if type(k) is not str or k not in ('person', 'by_level', 'orchestrator'): no('who_missing', at); return
        need, may = KIND[k]
        if 'action_keys' in v and k in ('action', 'by_level'): need = {**{x: t for x, t in need.items() if x != 'action_key'}, 'action_keys': two_keys}
        if 'action_key' in v and 'action_keys' in v and k in ('action', 'by_level', 'person'): no('bad_action_keys', at); return
        thing({**said, 'routes': named(way(False), 0), **need}, {**free, **may, **({'kind': name} if 'kind' in v else {})})(v, at)
        ways(v, at, k == 'task')
    def ways(v, at, helped):
        o, r = v.get('options'), v.get('routes')
        if type(o) is not list or type(r) is not dict or not all(type(x) is str for x in o): return
        if set(o) - set(r) - ({'failed'} if helped else set()) or set(r) - set(o): no('options_routes_differ', at)
    def steps(v, at):
        if type(v) is not list or not v: no('nothing_inside', at); return
        for x in v: step(x, at)
        ids = [x['stage_id'] for x in v if type(x) is dict and type(x.get('stage_id')) is str]
        if len(ids) != len(set(ids)): no('name_twice', at)
    block_talk = either(lambda v: type(v) is dict, thing({'it_changes_the_work': either(lambda v: type(v) is dict, way(False), name)}), one_of('beside'))
    def inside(v, at): thing({'stages': steps}, {'loops': counters(False), 'on_message': block_talk, 'about': text})(v, at)
    def part(v, at): thing({'stages': steps}, {'loops': counters(False), 'about': text, 'title': text})(v, at)
    def declared(state):
        def look(d, at):
            if type(d) is not dict: no('wrong_type', f'{at}: an object'); return
            t = d.get('type')
            if type(t) is not str or t not in TYPES or (t == 'id' and not state): no('type_not_allowed', at); return
            for k in d:
                if k not in {'type', 'used_by', 'why'} | TYPES[t] | ({'default', 'action'} if state else set()): no('unknown_field', f'{at}: {k}')
            if t == 'number' and not (whole(d.get('min')) and whole(d.get('max')) and 0 <= d['min'] <= d['max']): no('number_without_limits', at); return
            v = d.get('values')
            if t == 'word' and not (type(v) is list and v and all(is_name(x) for x in v) and len(set(v)) == len(v)): no('word_list_not_closed', at); return
            if t == 'id' and d.get('of') != 'run': no('id_not_ours', at); return
            if state and ('default' not in d or not fits(d, d['default']) or t == 'id' and d['default'] is not None): no('bad_default', at) # no run has begun yet
            if 'action' in d: name(d['action'], at)
            u = d.get('used_by')
            if type(u) is not list or not u or not all(is_name(x) for x in u) or len(set(u)) != len(u) or type(d.get('why')) is not str or not d['why'].strip(): no('nothing_uses_it', at)
        return look
    def setting(d, at):
        if type(d) is not dict: no('bad_setting', at); return
        v = d.get('default'); known = {'default', 'about'}; right = False
        if d.get('type') == 'word' or 'values' in d or 'from_project' in d:
            known |= {'type', 'values', 'from_project'}; w = d.get('values'); f = d.get('from_project')
            right = d.get('type') == 'word' and type(w) is list and len(w) > 1 and all(is_name(x) for x in w) and len(set(w)) == len(w) and type(v) is str and v in w and ('from_project' not in d or type(f) is str and f in FACTS and set(FACTS[f]['values']) == set(w))
        elif type(v) is list: right = all(type(x) is str and x.strip() for x in v) and len(set(v)) == len(v)
        else: known |= {'max'}; right = whole(v) and v >= 0 and ('max' not in d or whole(d['max']) and d['max'] >= v)
        if not right or set(d) - known or 'about' in d and type(d['about']) is not str: no('bad_setting', at)
    def block(v, at):
        if type(v) is not dict: no('wrong_type', f'{at}: a block'); return
        at = f"{at}/{v['stage_id']}" if type(v.get('stage_id')) is str else at
        thing({**said, 'routes': named(way(True), 0), 'state': named(declared(True)), 'inside': inside}, {'title': text})(v, at); ways(v, at, False)
    def blocks(v, at):
        if type(v) is not list or not v: no('nothing_inside', at); return
        for x in v: block(x, at)
        ids = [x['stage_id'] for x in v if type(x) is dict and type(x.get('stage_id')) is str]
        if len(ids) != len(set(ids)): no('name_twice', at)
    if type(spec) is not dict: return [('wrong_type', 'flow: an object')]
    if odd(spec): return [('wrong_type', f'flow: {odd(spec)} that can\'t be kept')]
    if spec.get('form') != FORM: return [('wrong_form', 'flow')]
    if spec.get('form_version') != VERSION: return [('other_form_version', f'flow: this checker knows {VERSION}')] # another version is never read half
    said_text = thing({'text': text, 'options': named(text, 1)}, {'words': named(text, 1), 'lines': named(text, 1), 'more': text, 'sections': many(text)})
    try:
        thing({'form': text, 'form_version': text, 'outcomes': many(name), 'says_done': many(name, 0), 'on_message': name, 'stages': blocks},
              {'about': text, 'title': text, 'workflow_id': lambda v, at: None if type(v) is str and re.match(r'[a-z0-9][a-z0-9-]{0,99}\Z', v) else no('wrong_type', at), 'settings': named(setting), 'inputs': named(declared(False)), 'loops': counters(True), 'parts': named(part), 'texts': named(said_text), 'on_failed': name})(spec, 'flow')
    except RecursionError: no('bad_way', 'flow: too deep')
    return list(dict.fromkeys(bad))

import test from 'node:test'
import assert from 'node:assert/strict'

import {
  buildFilterRegex,
  detectLogLevel,
  extractJsonSnippet,
  extractTraceId,
  findLogLevelToken,
  matchesLineFilter,
} from '../src/domain/logFormat.ts'

test('detects log levels from common log line tokens', () => {
  assert.equal(detectLogLevel('2026-12-25 10:39:24.105 INFO 123 --- [main] c.e.App : started'), 'info')
  assert.equal(detectLogLevel('2026-12-25 10:39:24.105 ERROR 123 --- [main] failed'), 'error')
  assert.equal(detectLogLevel('FATAL: database is unavailable'), 'error')
  assert.equal(detectLogLevel('WARN  cache miss'), 'warn')
  assert.equal(detectLogLevel('WARNING something happened'), 'warn')
  assert.equal(detectLogLevel('DEBUG payload={}'), 'debug')
  assert.equal(detectLogLevel('TRACE entering method'), 'debug')
  assert.equal(detectLogLevel('plain line without a level'), null)
})

test('detects the earliest log level token in a line', () => {
  assert.equal(detectLogLevel('INFO request failed: error handled gracefully'), 'info')
  assert.deepEqual(findLogLevelToken('prefix WARN suffix'), {
    level: 'warn',
    index: 7,
    length: 4,
    text: 'WARN',
  })
})

test('does not match level words inside longer identifiers', () => {
  assert.equal(detectLogLevel('myERRORHandler initialized'), null)
  assert.equal(detectLogLevel('information service ready'), null)
})

test('extracts 32-char lowercase hex trace ids', () => {
  assert.equal(
    extractTraceId('2026-12-25 INFO trace=45748967bf014fc2b735ad5eb5d43229 request done'),
    '45748967bf014fc2b735ad5eb5d43229',
  )
})

test('extracts UUID trace ids', () => {
  assert.equal(
    extractTraceId('request id 550e8400-e29b-41d4-a716-446655440000 completed'),
    '550e8400-e29b-41d4-a716-446655440000',
  )
})

test('extracts traceId fields with equals or colon separators', () => {
  assert.equal(extractTraceId('traceId=abcd1234 rest'), 'abcd1234')
  assert.equal(extractTraceId('traceId: request-12345'), 'request-12345')
  assert.equal(extractTraceId('{"traceId":"45748967bf014fc2b735ad5eb5d43229"}'), '45748967bf014fc2b735ad5eb5d43229')
  assert.equal(extractTraceId('"trace_id": "trace_abc_12345"'), 'trace_abc_12345')
})

test('returns null when no trace id is present', () => {
  assert.equal(extractTraceId('2026-12-25 INFO no identifier here'), null)
  assert.equal(extractTraceId('shortId=abc'), null)
})

test('extracts and formats a JSON object from a log line', () => {
  const line = '2026-12-25 10:39:24.105 INFO 123 --- [http] c.e.Api : response={"code":"ok","data":{"id":1}} done'
  const snippet = extractJsonSnippet(line)
  assert.ok(snippet)
  assert.equal(snippet.raw, '{"code":"ok","data":{"id":1}}')
  assert.deepEqual(JSON.parse(snippet.formatted), { code: 'ok', data: { id: 1 } })
  assert.match(snippet.formatted, /\n {2}"code": "ok"/)
})

test('extracts a JSON array from a log line', () => {
  const snippet = extractJsonSnippet('payload=[{"a":1},{"b":true}] trailing')
  assert.ok(snippet)
  assert.equal(snippet.raw, '[{"a":1},{"b":true}]')
  assert.deepEqual(JSON.parse(snippet.formatted), [{ a: 1 }, { b: true }])
})

test('respects strings and escaped quotes while scanning brackets', () => {
  const content = 'log msg={"text":"bracket } and \\" quote ]","nested":{"x":1}} end'
  const snippet = extractJsonSnippet(content)
  assert.ok(snippet)
  assert.equal(snippet.raw, '{"text":"bracket } and \\" quote ]","nested":{"x":1}}')
  assert.equal(JSON.parse(snippet.formatted).nested.x, 1)
})

test('recursively unescapes string values that contain JSON objects or arrays', () => {
  const line =
    '2026-12-25 INFO request payload={"requestParams":"{\\"objectId\\":\\"123\\"}","resMsg":"{\\"code\\":\\"ok\\"}"}'
  const snippet = extractJsonSnippet(line)
  assert.ok(snippet)
  const parsed = JSON.parse(snippet.formatted)
  assert.deepEqual(parsed.requestParams, { objectId: '123' })
  assert.deepEqual(parsed.resMsg, { code: 'ok' })
  assert.match(snippet.formatted, /\n {4}"objectId": "123"/)
})

test('skips non-JSON braces and finds the first valid JSON value', () => {
  const snippet = extractJsonSnippet('received {not json} then {"valid":true}')
  assert.ok(snippet)
  assert.equal(snippet.raw, '{"valid":true}')
})

test('returns null when a log line has no valid JSON snippet', () => {
  assert.equal(extractJsonSnippet('no json at all'), null)
  assert.equal(extractJsonSnippet('broken { "a": }'), null)
})

test('builds filter regex for plain text with OR support', () => {
  const regex = buildFilterRegex('taskAtTime|unread', false, true)
  assert.ok(regex)
  assert.equal(matchesLineFilter('line has unread badge', { include: 'taskAtTime|unread', exclude: '', regex: false, caseInsensitive: true }), true)
  assert.equal(matchesLineFilter('line is clean', { include: 'taskAtTime|unread', exclude: '', regex: false, caseInsensitive: true }), false)
})

test('plain filter treats regex metacharacters as literals', () => {
  const regex = buildFilterRegex('a.b[0]', false, false)
  assert.ok(regex)
  regex.lastIndex = 0
  assert.equal(regex.test('a.b[0]'), true)
  regex.lastIndex = 0
  assert.equal(regex.test('axb0'), false)
})

test('builds regex filters and supports case sensitivity', () => {
  const sensitive = buildFilterRegex('Error\\d+', true, false)
  assert.ok(sensitive)
  assert.equal(matchesLineFilter('Error123', { include: 'Error\\d+', exclude: '', regex: true, caseInsensitive: false }), true)
  assert.equal(matchesLineFilter('error123', { include: 'Error\\d+', exclude: '', regex: true, caseInsensitive: false }), false)
  assert.equal(matchesLineFilter('error123', { include: 'Error\\d+', exclude: '', regex: true, caseInsensitive: true }), true)
})

test('returns null for empty patterns', () => {
  assert.equal(buildFilterRegex('', false, true), null)
  assert.equal(buildFilterRegex('   ', true, true), null)
})

test('matchesLineFilter applies include and exclude filters together', () => {
  const opts = { include: 'order', exclude: 'unread|taskAtTime', regex: false, caseInsensitive: true }
  assert.equal(matchesLineFilter('order created ok', opts), true)
  assert.equal(matchesLineFilter('order unread notification', opts), false)
  assert.equal(matchesLineFilter('order taskattime sync', opts), false)
  assert.equal(matchesLineFilter('payment created', opts), false)
})

test('matchesLineFilter allows everything when include is empty', () => {
  const opts = { include: '', exclude: 'noise', regex: false, caseInsensitive: false }
  assert.equal(matchesLineFilter('important line', opts), true)
  assert.equal(matchesLineFilter('noise line', opts), false)
})

test('invalid regex never throws: include passes through and exclude is ignored', () => {
  const invalidInclude = { include: '[unterminated', exclude: '', regex: true, caseInsensitive: false }
  assert.equal(matchesLineFilter('anything', invalidInclude), true)
  assert.equal(buildFilterRegex('[unterminated', true, false), null)

  const invalidExclude = { include: '', exclude: '(unclosed', regex: true, caseInsensitive: false }
  assert.equal(matchesLineFilter('anything', invalidExclude), true)
})

test('filter regexes are reusable after matchesLineFilter resets lastIndex', () => {
  const regex = buildFilterRegex('error', false, true)
  assert.ok(regex)
  for (let index = 0; index < 3; index += 1) {
    regex.lastIndex = 0
    assert.equal(regex.test('ERROR'), true)
  }
  const opts = { include: 'error', exclude: '', regex: false, caseInsensitive: true }
  assert.equal(matchesLineFilter('ERROR once', opts), true)
  assert.equal(matchesLineFilter('ERROR twice', opts), true)
})

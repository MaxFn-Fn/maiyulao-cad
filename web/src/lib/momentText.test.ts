import assert from 'node:assert/strict'
import { test } from 'node:test'
import { momentText } from './format.ts'

test('a time is short today, and has its date on another day', () => {
  const at = new Date(2026, 11, 26, 14, 5).getTime()
  const said = (today: Date, language: string) => momentText(at, today.toDateString(), language).short.replace(/\s/g, ' ')
  assert.equal(said(new Date(2026, 11, 26, 23), 'en-US'), '2:05 PM')
  assert.equal(said(new Date(2026, 11, 26, 23), 'zh-CN'), '14:05')
  assert.equal(said(new Date(2026, 11, 27), 'en-US'), 'Dec 26, 2:05 PM')
  assert.equal(said(new Date(2026, 11, 27), 'zh-CN'), '12月26日 14:05')
  assert.match(said(new Date(2027, 0, 1), 'en-US'), /2026/)
  assert.match(momentText(at, '', 'en-US').full, /Saturday, December 26, 2026/)
})

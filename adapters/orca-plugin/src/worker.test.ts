import test from 'node:test'
import assert from 'node:assert/strict'
import os from 'node:os'
import path from 'node:path'
import { buildChatLaunchArgs, resolveMemoryRoot, resolvePythonExe, toWorktreeSelector } from './worker'

test('resolveMemoryRoot ignores installed plugin copy lacking muninn scripts', () => {
  const fakeInstalledSrc = path.join(
    os.tmpdir(),
    'fake-orca-data',
    'orca',
    'plugins',
    'local.muninn-panel',
    'src'
  )
  const resolved = resolveMemoryRoot({
    workerDir: fakeInstalledSrc,
    env: {},
    homeDir: path.join(os.tmpdir(), 'fake-home')
  })
  assert.ok(!resolved.toLowerCase().includes('fake-orca-data'), `Should not resolve to plugin dir: ${resolved}`)
  assert.ok(resolved.endsWith(path.join('.huginn-muninn', 'memory')))
})

test('buildChatLaunchArgs targets Orca native chat surface with disambiguated selector', () => {
  assert.equal(toWorktreeSelector('folder:abc-123'), 'folder:abc-123')
  assert.equal(toWorktreeSelector('id:repo-1::/workspace/demo-app'), 'id:repo-1::/workspace/demo-app')
  assert.equal(toWorktreeSelector('repo-1::/workspace/demo-app'), 'id:repo-1::/workspace/demo-app')

  const args1 = buildChatLaunchArgs('repo-1::/workspace/demo-app', 'Discuss pricing options')
  assert.equal(args1[0], 'agent')
  assert.equal(args1[1], 'launch')
  assert.equal(args1[args1.indexOf('--surface') + 1], 'chat')
  assert.ok(args1.includes('--focus'))
  assert.equal(args1[args1.indexOf('--worktree') + 1], 'id:repo-1::/workspace/demo-app')
  assert.equal(args1[args1.indexOf('--prompt') + 1], 'Discuss pricing options')

  const args2 = buildChatLaunchArgs('folder:xyz', 'Upgrade repeat lesson')
  assert.equal(args2[args2.indexOf('--worktree') + 1], 'folder:xyz')
})

test('resolvePythonExe returns OS-appropriate fallback', () => {
  assert.ok(resolvePythonExe('darwin').includes('python3'))
  assert.ok(resolvePythonExe('win32').toLowerCase().includes('python'))
})

// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

// The Discs setup step (WEB-623): how a DVD starts, and the insert animation. It saves the module's own settings
// (dvdStart, insertFx) through discSetupSave and closes; the host counts the step as done.
import { connect } from './witty.js'
import { applyTheme, h, problemText } from './dialog.js'

const STARTS = [
  { value: 'menu', title: 'Show the disc’s menu', text: 'Studio intros, then the menu with its buttons, chapters and extras.' },
  { value: 'title', title: 'Play the movie straight away', text: 'Skips the intros and menus. The menu is still one button away.' },
]

/** The body of the save, from what the form holds. */
export function setupBody(form) {
  const start = form.querySelector('input[name="dvdStart"]:checked')?.value
  return { dvdStart: start === 'title' ? 'title' : 'menu', insertFx: !!form.querySelector('#insertFx')?.checked }
}

/** The step's fields, filled in from the settings as they are. */
export function fields(now) {
  const legend = h('legend', { text: 'When a disc starts' })
  const cards = h('div', { class: 'cards' })
  for (const s of STARTS) {
    const input = h('input', { type: 'radio', name: 'dvdStart', id: `start-${s.value}`, value: s.value })
    input.checked = (now.dvdStart === 'title' ? 'title' : 'menu') === s.value
    cards.append(h('label', { class: 'card', for: input.id }, input, h('span', {}, h('strong', { text: s.title }), h('span', { class: 'hint', text: s.text }))))
  }
  const fx = h('input', { type: 'checkbox', id: 'insertFx' })
  fx.checked = now.insertFx !== false
  const tick = h('label', { class: 'tick', for: 'insertFx' }, fx, h('span', {}, h('strong', { text: 'Disc animation' }), h('span', { class: 'hint', text: 'A tray slides in, with drive sounds.' })))
  return [h('fieldset', {}, legend, cards), tick, h('p', { class: 'note', text: 'Discs with copy protection can’t be played.' })]
}

async function main() {
  const root = document.documentElement
  const form = document.getElementById('form')
  const body = document.getElementById('body')
  const status = document.getElementById('status')
  const say = (text) => (status.textContent = text)
  let witty
  try {
    witty = await connect()
  } catch (e) {
    return say(problemText(e))
  }
  applyTheme(root, witty.hello.theme)
  witty.on('theme.changed', (theme) => applyTheme(root, theme))
  const close = (result) => witty.close(result).catch(() => {})
  document.addEventListener('keydown', (e) => e.key === 'Escape' && close())
  let now
  try {
    now = await witty.call('discSetupDialog', {})
  } catch (e) {
    return say(problemText(e))
  }
  body.append(...fields(now))
  body.removeAttribute('aria-busy')
  const go = h('button', { type: 'submit', class: 'primary', text: 'Continue' })
  document.getElementById('foot').append(go)
  form.addEventListener('submit', async (e) => {
    e.preventDefault()
    go.disabled = true
    say('')
    try {
      await witty.call('discSetupSave', { body: setupBody(form) })
      await close({ saved: true })
    } catch (err) {
      say(problemText(err))
      go.disabled = false
    }
  })
  body.querySelector('input:checked')?.focus()
}

if (typeof document !== 'undefined' && document.getElementById('form')) main()

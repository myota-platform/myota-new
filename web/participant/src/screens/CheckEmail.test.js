import { describe, expect, it } from 'vitest'
import { mount, unmount } from 'svelte'

import { match } from '../router.js'
import CheckEmail from './CheckEmail.svelte'

/** Mounts a screen with a route, the way the shell does. */
function render(Screen, path, search = '') {
  const target = document.createElement('div')
  document.body.appendChild(target)
  const app = mount(Screen, { target, props: { route: match(path, search) } })
  const text = target.textContent
  unmount(app)
  target.remove()
  return text
}

describe('the check-email screen', () => {
  it('echoes the address back, because a typo is the failure it catches', () => {
    // P2's acceptance criterion, stated as rendered text: registration lands here with the
    // address the person typed visible on the page.
    const text = render(CheckEmail, '/check-email', '?address=ea7klk%40example.org')
    expect(text).toContain('ea7klk@example.org')
    expect(text).toContain('Check your email')
  })

  it('does not claim to have sent anything it was not told an address for', () => {
    const text = render(CheckEmail, '/check-email')
    expect(text).toContain('Check your email')
    expect(text).not.toContain('Resend the link')
  })
})

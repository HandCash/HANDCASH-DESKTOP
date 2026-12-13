import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, it, vi } from 'vitest'

import { NavBreadcrumb, NavBreadcrumbTrail, navBreadcrumbBack } from './NavBreadcrumb'

describe('NavBreadcrumb root omission', () => {
  it('computes back handler from full stack including dropped root', () => {
    const clearChild = vi.fn()
    const openSwap = vi.fn()

    const twoLevel = [
      { label: 'Activity', onClick: clearChild },
      { label: 'Send' },
    ]
    expect(navBreadcrumbBack(twoLevel)).toBe(clearChild)

    const threeLevel = [
      { label: 'Activity', onClick: clearChild },
      { label: 'Swap', onClick: openSwap },
      { label: 'Offers' },
    ]
    expect(navBreadcrumbBack(threeLevel)).toBe(openSwap)
  })

  it('renders single child crumb without root label or leading separator', () => {
    const clearChild = vi.fn()
    const full = [
      { label: 'Activity', onClick: clearChild },
      { label: 'Send' },
    ]
    const display = full.slice(1)

    const trailHtml = renderToStaticMarkup(
      createElement(NavBreadcrumbTrail, {
        crumbs: display,
        className: 'nav-breadcrumb wallet-nav-titlebar-crumbs',
      })
    )
    expect(trailHtml).toContain('Send')
    expect(trailHtml).not.toContain('Activity')
    expect(trailHtml).not.toContain('nav-breadcrumb-sep')

    const compactHtml = renderToStaticMarkup(
      createElement(NavBreadcrumb, {
        crumbs: display,
        onBack: navBreadcrumbBack(full),
      })
    )
    expect(compactHtml).toContain('Send')
    expect(compactHtml).not.toContain('Activity')
    expect(compactHtml).not.toContain('nav-breadcrumb-sep')
    expect(compactHtml).toContain('aria-label="Back"')
  })

  it('renders nested child crumbs with separator only between non-root crumbs', () => {
    const clearChild = vi.fn()
    const openSwap = vi.fn()
    const full = [
      { label: 'Activity', onClick: clearChild },
      { label: 'Swap', onClick: openSwap },
      { label: 'Offers' },
    ]
    const display = full.slice(1)

    const html = renderToStaticMarkup(
      createElement(NavBreadcrumb, {
        crumbs: display,
        onBack: navBreadcrumbBack(full),
      })
    )
    expect(html).not.toContain('Activity')
    expect(html).toContain('Swap')
    expect(html).toContain('Offers')
    expect(html).not.toContain('nav-breadcrumb-sep--leading')
    expect(html.match(/nav-breadcrumb-sep/g)?.length).toBe(1)
    expect(html).toContain('aria-label="Back"')
  })
})

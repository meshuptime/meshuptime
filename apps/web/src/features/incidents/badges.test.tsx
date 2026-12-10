import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { ImpactBadge, LifecycleBadge } from './badges'
import { impactTone, lifecycleTone } from './tones'

describe('incident badge tones', () => {
  it('lifecycle: provisional warn, open down, resolved ok, merged muted', () => {
    expect(lifecycleTone('provisional')).toBe('warn')
    expect(lifecycleTone('open')).toBe('down')
    expect(lifecycleTone('resolved')).toBe('ok')
    expect(lifecycleTone('merged')).toBe('muted')
  })

  it('impact: minor warn, major and critical down', () => {
    expect(impactTone('minor')).toBe('warn')
    expect(impactTone('major')).toBe('down')
    expect(impactTone('critical')).toBe('down')
  })

  it('critical is bold; major is not', () => {
    render(
      <>
        <ImpactBadge impact="critical" />
        <ImpactBadge impact="major" />
      </>,
    )
    expect(screen.getByText('critical')).toHaveClass('font-bold')
    expect(screen.getByText('major')).not.toHaveClass('font-bold')
  })

  it('renders the lifecycle text', () => {
    render(<LifecycleBadge lifecycle="provisional" />)
    expect(screen.getByText('provisional')).toBeInTheDocument()
  })
})

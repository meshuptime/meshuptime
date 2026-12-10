import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { Logo } from './logo'

describe('Logo', () => {
  it('is an accessible image with seven nodes', () => {
    const { container } = render(<Logo />)
    expect(screen.getByRole('img', { name: 'meshuptime' })).toBeInTheDocument()
    expect(container.querySelectorAll('circle')).toHaveLength(7)
  })
})

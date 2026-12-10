import { beforeEach, describe, expect, it } from 'vitest'
import { applyStoredTheme, getTheme, setTheme } from './theme'

const dark = () => document.documentElement.classList.contains('dark')

describe('theme', () => {
  beforeEach(() => {
    localStorage.clear()
    document.documentElement.classList.remove('dark')
  })

  it('defaults to dark with an empty store', () => {
    expect(getTheme()).toBe('dark')
    applyStoredTheme()
    expect(dark()).toBe(true)
  })

  it('setTheme persists and toggles the dark class', () => {
    setTheme('light')
    expect(localStorage.getItem('mu-theme')).toBe('light')
    expect(dark()).toBe(false)
    expect(getTheme()).toBe('light')
    setTheme('dark')
    expect(dark()).toBe(true)
  })
})

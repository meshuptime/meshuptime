import { renderHook } from '@testing-library/react'
import { useForm } from 'react-hook-form'
import { describe, expect, it } from 'vitest'
import { ApiError } from '@/api/errors'
import { applyFieldErrors } from './forms'

describe('applyFieldErrors', () => {
  it('sets errors on matching fields and returns unmatched', () => {
    const { result } = renderHook(() => useForm<{ name: string; interval: number }>({ defaultValues: { name: '', interval: 0 } }))
    const err = new ApiError({
      status: 422,
      code: 'validation-failed',
      title: 'Invalid',
      fieldErrors: [
        { field: 'name', message: 'too long' },
        { field: 'interval_seconds', message: 'too small' },
        { field: 'check.url', message: 'bad url' },
      ],
    })
    const left = applyFieldErrors(result.current as never, err, { interval_seconds: 'interval' })
    expect(result.current.getFieldState('name').error?.message).toBe('too long')
    expect(result.current.getFieldState('interval').error?.message).toBe('too small')
    expect(left).toEqual([{ field: 'check.url', message: 'bad url' }])
  })
})

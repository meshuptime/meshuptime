import type { SVGProps } from 'react'

const NODES: ReadonlyArray<readonly [number, number]> = [
  [60, 12],
  [101.6, 36],
  [101.6, 84],
  [60, 108],
  [18.4, 84],
  [18.4, 36],
  [60, 60],
]

/** The meshuptime mark: a hexagon mesh of seven nodes (site/src/assets/mark.svg). */
export function Logo(props: SVGProps<SVGSVGElement>) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      viewBox="0 0 120 120"
      fill="none"
      role="img"
      aria-label="meshuptime"
      {...props}
    >
      <g stroke="var(--mu-edge)" strokeWidth="3.2" strokeLinecap="round">
        <path d="M60 12 L101.6 36 L101.6 84 L60 108 L18.4 84 L18.4 36 Z" strokeLinejoin="round" />
        <path d="M60 60 L60 12 M60 60 L18.4 36 M60 60 L101.6 36 M60 60 L18.4 84 M60 60 L101.6 84" />
      </g>
      <g fill="var(--mu-green)">
        {NODES.map(([cx, cy]) => (
          <circle key={`${cx}-${cy}`} cx={cx} cy={cy} r="8" />
        ))}
      </g>
    </svg>
  )
}

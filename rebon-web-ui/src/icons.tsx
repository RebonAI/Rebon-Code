/* The icon set the desktop design uses (Agent Studio v4): 24-unit strokes,
 * 1.7 wide, sized by font-size. Keep this the one place icons live. */

import type { ReactNode, SVGProps } from "react";

type IconProps = SVGProps<SVGSVGElement> & { size?: number | string };

function Svg({ children, size, fill, ...rest }: IconProps & { children: ReactNode }) {
  return (
    <svg
      width={size ?? "1em"}
      height={size ?? "1em"}
      viewBox="0 0 24 24"
      fill={fill ?? "none"}
      stroke={fill ? "none" : "currentColor"}
      strokeWidth={1.7}
      strokeLinecap="round"
      strokeLinejoin="round"
      style={{ flex: "none", display: "block" }}
      aria-hidden="true"
      {...rest}
    >
      {children}
    </svg>
  );
}

const L = (x1: number, y1: number, x2: number, y2: number) => <line x1={x1} y1={y1} x2={x2} y2={y2} />;
const C = (cx: number, cy: number, r: number) => <circle cx={cx} cy={cy} r={r} />;
const R = (x: number, y: number, w: number, h: number, rx = 0) => <rect x={x} y={y} width={w} height={h} rx={rx} />;

export const Icon = {
  plus: (p: IconProps) => <Svg {...p}>{L(12, 5, 12, 19)}{L(5, 12, 19, 12)}</Svg>,
  search: (p: IconProps) => <Svg {...p}>{C(11, 11, 7)}{L(16.5, 16.5, 21, 21)}</Svg>,
  compose: (p: IconProps) => (
    <Svg {...p}>
      <path d="M19 13.5V18a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2h4.5" />
      <path d="M14 10l6.2-6.2a1.7 1.7 0 0 1 2.4 2.4L16.4 12.4l-3.2.8z" />
    </Svg>
  ),
  folder: (p: IconProps) => (
    <Svg {...p}>
      <path d="M3 7a2 2 0 0 1 2-2h3.5l2 2H19a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" />
    </Svg>
  ),
  settings: (p: IconProps) => <Svg {...p}>{L(4, 8, 20, 8)}{L(4, 16, 20, 16)}{C(9, 8, 2.2)}{C(15, 16, 2.2)}</Svg>,
  sun: (p: IconProps) => (
    <Svg {...p}>
      {C(12, 12, 4)}{L(12, 2, 12, 4.5)}{L(12, 19.5, 12, 22)}{L(2, 12, 4.5, 12)}{L(19.5, 12, 22, 12)}{L(4.9, 4.9, 6.6, 6.6)}{L(17.4, 17.4, 19.1, 19.1)}{L(17.4, 6.6, 19.1, 4.9)}{L(4.9, 19.1, 6.6, 17.4)}
    </Svg>
  ),
  moon: (p: IconProps) => (
    <Svg {...p}>
      <path d="M20 14.5A8 8 0 1 1 9.5 4a6.2 6.2 0 0 0 10.5 10.5z" />
    </Svg>
  ),
  panel: (p: IconProps) => <Svg {...p}>{R(3, 5, 18, 14, 2.5)}{L(14.5, 5, 14.5, 19)}</Svg>,
  sidebar: (p: IconProps) => <Svg {...p}>{R(3, 5, 18, 14, 2.5)}{L(9, 5, 9, 19)}</Svg>,
  shield: (p: IconProps) => (
    <Svg {...p}>
      <path d="M12 3l7 2.6v5.4c0 4.3-3 6.9-7 8.5-4-1.6-7-4.2-7-8.5V5.6z" />
    </Svg>
  ),
  help: (p: IconProps) => (
    <Svg {...p}>
      {C(12, 12, 9)}
      <path d="M9.3 9.2a2.8 2.8 0 1 1 3.8 2.6c-.8.4-1.1 1-1.1 1.9" />
      {L(12, 16.7, 12, 16.9)}
    </Svg>
  ),
  alert: (p: IconProps) => (
    <Svg {...p}>
      <path d="M12 4 21 20H3z" />
      {L(12, 10, 12, 14.5)}{L(12, 17, 12, 17.2)}
    </Svg>
  ),
  send: (p: IconProps) => (
    <Svg {...p}>
      {L(12, 20, 12, 5)}
      <path d="M5.5 11.5 12 5l6.5 6.5" />
    </Svg>
  ),
  check: (p: IconProps) => (
    <Svg {...p}>
      <path d="M5 12.5 10 17.5 19.5 7" />
    </Svg>
  ),
  chevR: (p: IconProps) => (
    <Svg {...p}>
      <path d="M9 6l6 6-6 6" />
    </Svg>
  ),
  chevL: (p: IconProps) => (
    <Svg {...p}>
      <path d="M15 6l-6 6 6 6" />
    </Svg>
  ),
  chevD: (p: IconProps) => (
    <Svg {...p}>
      <path d="M6 9l6 6 6-6" />
    </Svg>
  ),
  terminal: (p: IconProps) => (
    <Svg {...p}>
      <path d="M5 8l3.5 3.5L5 15" />
      {L(12, 16, 18, 16)}
    </Svg>
  ),
  code: (p: IconProps) => (
    <Svg {...p}>
      <path d="M9 8l-4 4 4 4" />
      <path d="M15 8l4 4-4 4" />
    </Svg>
  ),
  file: (p: IconProps) => (
    <Svg {...p}>
      <path d="M7 3h7l4 4v13a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1z" />
      <path d="M14 3v4h4" />
    </Svg>
  ),
  globe: (p: IconProps) => (
    <Svg {...p}>
      {C(12, 12, 9)}{L(3, 12, 21, 12)}
      <path d="M12 3c2.5 2.4 4 5.6 4 9s-1.5 6.6-4 9c-2.5-2.4-4-5.6-4-9s1.5-6.6 4-9z" />
    </Svg>
  ),
  list: (p: IconProps) => <Svg {...p}>{L(9, 7, 20, 7)}{L(9, 12, 20, 12)}{L(9, 17, 20, 17)}{C(5, 7, 1.3)}{C(5, 12, 1.3)}{C(5, 17, 1.3)}</Svg>,
  branch: (p: IconProps) => (
    <Svg {...p}>
      {C(6, 6, 2.4)}{C(6, 18, 2.4)}{C(18, 8, 2.4)}
      <path d="M6 8.4v7.2" />
      <path d="M18 10.4c0 3.2-3.6 3.6-6 3.6" />
    </Svg>
  ),
  bolt: (p: IconProps) => (
    <Svg {...p}>
      <path d="M13 3 5 13h5l-1 8 8-10h-5z" />
    </Svg>
  ),
  book: (p: IconProps) => <Svg {...p}>{R(5, 4, 14, 16, 1.5)}{L(9, 4, 9, 20)}</Svg>,
  chat: (p: IconProps) => (
    <Svg {...p}>
      <path d="M5 6a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H9l-4 3z" />
    </Svg>
  ),
  x: (p: IconProps) => <Svg {...p}>{L(6, 6, 18, 18)}{L(18, 6, 6, 18)}</Svg>,
  kanban: (p: IconProps) => <Svg {...p}>{R(4, 4, 5, 16, 1)}{R(10.5, 4, 5, 11, 1)}{R(17, 4, 3.5, 7, 1)}</Svg>,
  refresh: (p: IconProps) => (
    <Svg {...p}>
      <path d="M21 12a9 9 0 1 1-2.64-6.36" />
      <path d="M21 3.5v5h-5" />
    </Svg>
  ),
  clock: (p: IconProps) => (
    <Svg {...p}>
      {C(12, 12, 8.5)}
      <path d="M12 7.5v5l3 2" />
    </Svg>
  ),
  lock: (p: IconProps) => (
    <Svg {...p}>
      {R(4, 10.5, 16, 10, 2)}
      <path d="M8 10.5V7.5a4 4 0 0 1 8 0v3" />
    </Svg>
  ),
  arrowR: (p: IconProps) => (
    <Svg {...p}>
      {L(5, 12, 19, 12)}
      <path d="M13 6l6 6-6 6" />
    </Svg>
  ),
  spark: (p: IconProps) => (
    <Svg {...p} fill="currentColor">
      <path d="M12 2.5l1.9 6 6.1 1.5-6.1 1.5L12 17.5l-1.9-6L4 10l6.1-1.5z" />
    </Svg>
  ),
  cpu: (p: IconProps) => (
    <Svg {...p}>
      {R(7, 7, 10, 10, 2)}{L(4, 10, 7, 10)}{L(4, 14, 7, 14)}{L(17, 10, 20, 10)}{L(17, 14, 20, 14)}{L(10, 4, 10, 7)}{L(14, 4, 14, 7)}
    </Svg>
  ),
  trash: (p: IconProps) => (
    <Svg {...p}>
      {L(5, 7, 19, 7)}
      <path d="M8 7V5h8v2" />
      <path d="M7 7l1 13h8l1-13" />
    </Svg>
  ),
  pause: (p: IconProps) => (
    <Svg {...p} fill="currentColor">
      {R(7, 5, 3.6, 14, 1.2)}{R(13.4, 5, 3.6, 14, 1.2)}
    </Svg>
  ),
  stop: (p: IconProps) => (
    <Svg {...p} fill="currentColor">
      {R(6.5, 6.5, 11, 11, 2.5)}
    </Svg>
  ),
  image: (p: IconProps) => (
    <Svg {...p}>
      {R(3, 5, 18, 14, 2)}{C(8.5, 10, 1.6)}
      <path d="M21 16l-5.5-5.5L7 19" />
    </Svg>
  ),
  brain: (p: IconProps) => (
    <Svg {...p}>
      <path d="M9 4.5a3 3 0 0 0-3 3v1a3 3 0 0 0-1.5 5.6A3.5 3.5 0 0 0 9 19.5h3V4.5z" />
      <path d="M15 4.5a3 3 0 0 1 3 3v1a3 3 0 0 1 1.5 5.6A3.5 3.5 0 0 1 15 19.5h-3V4.5z" />
    </Svg>
  ),
  keyboard: (p: IconProps) => <Svg {...p}>{R(3, 6, 18, 12, 2)}{L(7, 10, 7, 10.2)}{L(11, 10, 11, 10.2)}{L(15, 10, 15, 10.2)}{L(8, 14, 16, 14)}</Svg>,
  rewind: (p: IconProps) => (
    <Svg {...p}>
      <path d="M3 12a9 9 0 1 0 2.64-6.36" />
      <path d="M3 3.5v5h5" />
      <path d="M12 7.5v5l3 2" />
    </Svg>
  ),
  gauge: (p: IconProps) => (
    <Svg {...p}>
      <path d="M4 14a8 8 0 1 1 16 0" />
      <path d="M12 14l3.5-4" />
      {C(12, 14, 1.2)}
    </Svg>
  ),
};

export type IconName = keyof typeof Icon;

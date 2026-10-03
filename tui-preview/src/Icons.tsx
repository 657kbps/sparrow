const paths = {
  chevronLeft: 'm14 6-6 6 6 6',
  chevronRight: 'm10 6 6 6-6 6',
  reset: 'M3 11a9 9 0 1 1 2.6 7M3 4v7h7',
  copy: 'M9 9h11v11H9zM15 9V4H4v11h5',
  download: 'M12 3v12m-5-5 5 5 5-5M4 16v5h16v-5',
  close: 'm6 6 12 12M6 18 18 6',
  settings: 'M4 7h16M4 17h16M8 4v6M16 14v6',
  info: 'M12 11v6M12 7h.01',
  bird: 'M3 13c3-1 4-4 6-7 1 3 3 4 6 4l5-2-2 5c-2 5-7 7-11 4l-4-4Z',
} as const;

export function Icon({
  name,
  className = 'size-4',
}: {
  name: keyof typeof paths;
  className?: string;
}) {
  return (
    <svg
      className={className}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d={paths[name]} />
      {name === 'info' && <circle cx="12" cy="12" r="9" />}
    </svg>
  );
}

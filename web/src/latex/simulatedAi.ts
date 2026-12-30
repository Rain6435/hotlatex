/** Stands in for a language model, to try suggestions without an API key. */
import type { SuggestionStream } from '../ui/suggestion.ts';

export const SIMULATED_REPLY = String.raw`\paragraph{Highlights.} Three changes made the \textbf{largest difference}:
\begin{enumerate}
  \item Latency fell by \textbf{85\%} after a redesign of the \emph{ingestion pipeline}.
  \item One patch now costs $O(\log N)$ instead of $O(N)$, as
        \[ T(N) = \alpha \log_{16} N + \beta . \]
  \item Every revision is \underline{appended}, never rewritten.
\end{enumerate}
\begin{center}
\begin{tabular}{lr}
  Before & 1200\,ms \\
  After  & 180\,ms
\end{tabular}
\end{center}
`;

/** Writes `reply` to `stream` a few characters at a time, until the suggestion goes away. */
export function simulateReply(
  stream: SuggestionStream,
  reply = SIMULATED_REPLY,
  delayMs = 30,
): void {
  const pieces = reply.match(/[^]{1,4}/g) ?? [];
  const timer = setInterval(() => {
    const piece = pieces.shift();
    if (piece === undefined) {
      clearInterval(timer);
      stream.finish();
    } else {
      stream.write(piece);
    }
  }, delayMs);
  stream.signal.addEventListener('abort', () => clearInterval(timer));
}

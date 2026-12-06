import { useState } from "react";
import { keepOpenFor } from "./bridge";
import { AUTO_LOCK_CHOICES, NEVER, autoLockMinutes, setAutoLockMinutes } from "./lock-time";

const count = (many: number, one: string) => `${many} ${one}${many === 1 ? "" : "s"}`;
const length = (minutes: number) => (minutes === NEVER ? "Never" : minutes < 60 ? count(minutes, "minute") : minutes < 2880 ? count(minutes / 60, "hour") : count(minutes / 1440, "day"));

/** The Settings row on locking: after how long without a press the wallet locks by itself */
export function AutoLock() {
  const [minutes, setMinutes] = useState(autoLockMinutes);
  return (
    <div className="item">
      <div className="name">Auto-lock</div>
      <select
        className="pick"
        value={minutes}
        aria-label="Auto-lock"
        onChange={(event) => {
          const picked = Number(event.target.value);
          setMinutes(picked);
          setAutoLockMinutes(picked);
          keepOpenFor(picked);
        }}
      >
        {AUTO_LOCK_CHOICES.map((choice) => (
          <option key={choice} value={choice}>
            {length(choice)}
          </option>
        ))}
      </select>
    </div>
  );
}

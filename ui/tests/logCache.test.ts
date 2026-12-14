import { expect, test } from "vite-plus/test";
import { WindowCache } from "../src/lib/logCache";

test("retains stream identity, evicts old windows and discards gaps", () => {
  const cache = new WindowCache(2);
  cache.put(0, [{ text: "out", stream: "stdout" }]);
  cache.append(1, [{ text: "err", stream: "stderr" }]);
  expect(cache.get(1)).toEqual({ text: "err", stream: "stderr" });
  cache.clear();
  expect(cache.get(0)).toBeUndefined();
  cache.put(0, Array.from({ length: 200 }, (_, i) => ({ text: String(i), stream: "stdout" })));
  cache.put(1, [{ text: "200", stream: "stderr" }]);
  cache.touch(0);
  cache.put(2, [{ text: "400", stream: "stdout" }]);
  cache.trim(new Set([0]));
  expect(cache.get(200)).toBeUndefined();
  expect(cache.get(400)?.text).toBe("400");
  cache.append(402, [{ text: "gap", stream: "stderr" }]);
  expect(cache.get(400)).toBeUndefined();
});

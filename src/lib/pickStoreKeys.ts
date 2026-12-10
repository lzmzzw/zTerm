// Author: Liz
export function pickStoreKeys<T extends object, const K extends readonly (keyof T)[]>(
  state: T,
  keys: K,
): Pick<T, K[number]> {
  const picked = {} as Pick<T, K[number]>;
  for (const key of keys) {
    picked[key] = state[key];
  }
  return picked;
}

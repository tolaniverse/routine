// k6 load test for tinyurl: 90% redirects, 10% new links.
//   k6 run -e VUS=100 -e REUSE=1 examples/tinyurl/load.js
import http from "k6/http";
import { check } from "k6";

const base = __ENV.BASE || "http://127.0.0.1:8080";
const digits = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const code = (n) => { let s = ""; while (n > 0) { s = digits[n % 62] + s; n = Math.floor(n / 62); } return s || "0"; };

export const options = {
  vus: Number(__ENV.VUS || 50),
  duration: __ENV.DURATION || "20s",
  noConnectionReuse: __ENV.REUSE !== "1",
  discardResponseBodies: true,
  summaryTrendStats: ["avg", "med", "p(95)", "p(99)", "max"],
};

export default function () {
  if (Math.random() < 0.1) {
    const r = http.post(`${base}/shorten`, `https://example.com/new/${__VU}/${__ITER}`, { timeout: "10s" });
    check(r, { created: (r) => r.status === 201 });
  } else {
    const id = 1 + Math.floor(Math.random() * 100000);
    const r = http.get(`${base}/${code(id)}`, { redirects: 0, timeout: "10s" });
    check(r, { redirected: (r) => r.status === 301 });
  }
}

const crypto = require('crypto');
const RGUARD = process.env.RGUARD_URL || 'http://127.0.0.1:7878';

const codes = new Map();   // email -> code
const sessions = new Map(); // token -> email

async function sendEmail(to, code) {
  const r = await fetch(`${RGUARD}/v3/mail/send`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: 'Bearer SG.fixture' },
    body: JSON.stringify({
      personalizations: [{ to: [{ email: to }] }],
      from: { email: 'no-reply@fixture.test' },
      subject: 'Your sign-in code',
      content: [{ type: 'text/plain', value: `Your sign-in code is ${code}. It expires in 10 minutes.` }],
    }),
  });
  if (!r.ok) throw new Error(`email failed: ${r.status}`);
}

const newCode = () => String(crypto.randomInt(0, 1000000)).padStart(6, '0');
const newToken = () => crypto.randomBytes(24).toString('hex');

module.exports = { codes, sessions, sendEmail, newCode, newToken };

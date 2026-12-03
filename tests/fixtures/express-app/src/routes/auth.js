const express = require('express');
const { z } = require('zod');
const { validate } = require('../middleware/validate');
const store = require('../store');

const router = express.Router();

const RequestCodeSchema = z.object({
  email: z.string().email(),
  locale: z.enum(['en', 'fr']).optional(),
});

const VerifyCodeSchema = z.object({
  email: z.string().email(),
  code: z.string().length(6).regex(/^\d{6}$/),
});

router.post('/otp/request', validate(RequestCodeSchema), async (req, res) => {
  const { email } = req.body;
  const code = store.newCode();
  store.codes.set(email, code);
  await store.sendEmail(email, code);
  res.status(202).json({ sent: true });
});

router.post('/otp/verify', validate(VerifyCodeSchema), (req, res) => {
  const { email, code } = req.body;
  if (store.codes.get(email) !== code) return res.status(401).json({ error: 'invalid code' });
  store.codes.delete(email);
  const token = store.newToken();
  store.sessions.set(token, email);
  res.json({ data: { token, expiresIn: 3600 } });
});

module.exports = router;

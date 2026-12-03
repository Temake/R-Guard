const { Router } = require('express');

const router = Router();

router.get('/me', (req, res) => res.json({ email: req.user.email }));
router.patch('/me', (req, res) => {
  const { displayName } = req.body;
  res.json({ email: req.user.email, displayName });
});

module.exports = { router };

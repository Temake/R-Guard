const { sessions } = require('../store');

function requireAuth(req, res, next) {
  const token = (req.headers.authorization || '').replace(/^Bearer /, '');
  const email = sessions.get(token);
  if (!email) return res.status(401).json({ error: 'unauthorized' });
  req.user = { email };
  next();
}

module.exports = { requireAuth };

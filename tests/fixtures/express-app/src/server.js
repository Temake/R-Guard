// Test fixture: Express app with passwordless email OTP (sent through the SendGrid API).
// Run: node src/server.js   (R-Guard must be on RGUARD_URL, default http://127.0.0.1:7878)
const express = require('express');
const authRoutes = require('./routes/auth');
const { router: accountRoutes } = require('./routes/account');
const { requireAuth } = require('./middleware/auth');

const app = express();
app.use(express.json());
app.use('/api/auth', authRoutes);
app.use('/api/account', requireAuth, accountRoutes);

const PORT = process.env.PORT || 4765;
app.listen(PORT, () => console.log(`fixture listening on ${PORT}`));

// Validates req.body against a zod schema.
const validate = (schema) => (req, res, next) => {
  const result = schema.safeParse(req.body);
  if (!result.success) return res.status(422).json({ errors: result.error.issues });
  req.body = result.data;
  next();
};

module.exports = { validate };

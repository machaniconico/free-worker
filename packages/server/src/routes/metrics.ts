import type { FastifyInstance } from 'fastify';
import { computeSubscriptionMetrics } from '@free-worker/core';

interface SubscriptionMetricsQuery {
  month?: string;
}

const MONTH_PATTERN = /^\d{4}-\d{2}$/;

export async function metricsRoutes(app: FastifyInstance): Promise<void> {
  app.get<{ Querystring: SubscriptionMetricsQuery }>('/api/metrics/subscriptions', async (req, reply) => {
    const month = req.query.month ?? currentMonth();
    if (!MONTH_PATTERN.test(month)) {
      reply.code(400);
      return { error: 'invalid_month', message: 'month must be YYYY-MM' };
    }

    try {
      return computeSubscriptionMetrics(app.db, { month });
    } catch (error) {
      reply.code(400);
      return { error: 'invalid_month', message: error instanceof Error ? error.message : 'invalid month' };
    }
  });
}

function currentMonth(): string {
  const now = new Date();
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}`;
}

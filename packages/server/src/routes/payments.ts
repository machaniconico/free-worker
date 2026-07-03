import type { FastifyInstance } from 'fastify';
import {
  PaymentInvalidPaidOnError,
  PaymentOrderNotFoundError,
  PaymentTerminalOrderError,
  deletePayment,
  listPaymentsByOrder,
  paymentSummaryForOrder,
  recordPayment,
  type RecordPaymentInput,
} from '@free-worker/core';

interface PaymentQuery {
  orderId?: string;
}

interface IdParams {
  id: string;
}

const isoDatePattern = '^\\d{4}-\\d{2}-\\d{2}$';

export async function paymentsRoutes(app: FastifyInstance): Promise<void> {
  app.post<{ Body: { orderId: number; paidOn: string; amount: number; method?: string | null; note?: string | null } }>(
    '/',
    {
      schema: {
        body: {
          type: 'object',
          required: ['orderId', 'paidOn', 'amount'],
          additionalProperties: false,
          properties: {
            orderId: { type: 'integer', minimum: 1 },
            paidOn: { type: 'string', pattern: isoDatePattern },
            amount: { type: 'integer', minimum: 1 },
            method: { anyOf: [{ type: 'string' }, { type: 'null' }] },
            note: { anyOf: [{ type: 'string' }, { type: 'null' }] },
          },
        },
      },
    },
    async (req, reply) => {
      try {
        const created = recordPayment(app.db, req.body as RecordPaymentInput);
        reply.code(201);
        return created;
      } catch (error) {
        if (error instanceof PaymentOrderNotFoundError) {
          reply.code(404);
          return { error: 'order_not_found', message: error.message };
        }
        if (error instanceof PaymentTerminalOrderError) {
          reply.code(409);
          return { error: 'terminal_order', message: error.message };
        }
        if (error instanceof PaymentInvalidPaidOnError) {
          reply.code(400);
          return { error: 'invalid_paid_on', message: error.message };
        }
        reply.code(400);
        return invalidPayload(error);
      }
    },
  );

  app.get<{ Querystring: PaymentQuery }>(
    '/',
    {
      schema: {
        querystring: {
          type: 'object',
          required: ['orderId'],
          additionalProperties: false,
          properties: {
            orderId: { type: 'integer', minimum: 1 },
          },
        },
      },
    },
    async (req, reply) => {
      const orderId = Number(req.query.orderId);
      try {
        return {
          payments: listPaymentsByOrder(app.db, orderId),
          summary: paymentSummaryForOrder(app.db, orderId),
        };
      } catch (error) {
        if (error instanceof PaymentOrderNotFoundError) {
          reply.code(404);
          return { error: 'order_not_found', message: error.message };
        }
        reply.code(400);
        return invalidPayload(error);
      }
    },
  );

  app.delete<{ Params: IdParams }>('/:id', async (req, reply) => {
    const id = parseId(req.params.id);
    if (id == null) {
      reply.code(400);
      return { error: 'invalid_id' };
    }
    try {
      const deleted = deletePayment(app.db, id);
      if (!deleted) {
        reply.code(404);
        return { error: 'not_found' };
      }
      reply.code(204);
      return undefined;
    } catch (error) {
      if (error instanceof PaymentOrderNotFoundError) {
        reply.code(404);
        return { error: 'order_not_found', message: error.message };
      }
      reply.code(400);
      return invalidPayload(error);
    }
  });
}

function parseId(id: string): number | null {
  if (!/^\d+$/.test(id)) return null;
  const parsed = Number(id);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : null;
}

function invalidPayload(error: unknown): { error: string; message: string } {
  return { error: 'invalid_payload', message: error instanceof Error ? error.message : 'invalid payload' };
}

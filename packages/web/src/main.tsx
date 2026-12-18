import React, { type ReactNode } from 'react';
import ReactDOM from 'react-dom/client';
import { createBrowserRouter, RouterProvider } from 'react-router-dom';
import { App } from './App.js';
import { createAppRouter } from './components/LegacyRedirect.js';
import { isTauriDesktop } from './api.js';
import { initTheme } from './lib/theme.js';
import { buildChildRoutes, buildExtraRoutes, type CanonicalPath, type ExtraPath, type PrintPath } from './lib/workspaces.js';
import { HomePage } from './pages/HomePage.js';
import { SettingsPage } from './pages/SettingsPage.js';
import { DashboardPage } from './pages/DashboardPage.js';
import { CashflowPage } from './pages/CashflowPage.js';
import { ProfilePage } from './pages/ProfilePage.js';
import { ChecklistPage } from './pages/ChecklistPage.js';
import { ProductsPage } from './pages/ProductsPage.js';
import { SalesPage } from './pages/SalesPage.js';
import { ExpensesPage } from './pages/ExpensesPage.js';
import { BackupPage } from './pages/BackupPage.js';
import { DocumentsPage } from './pages/DocumentsPage.js';
import { CustomersPage } from './pages/CustomersPage.js';
import { ContentPage } from './pages/ContentPage.js';
import { AuditPage } from './pages/AuditPage.js';
import { TaxReportPage } from './pages/TaxReportPage.js';
import { InvoicePrintPage } from './pages/InvoicePrintPage.js';
import { ReceiptPrintPage } from './pages/ReceiptPrintPage.js';
import { DeliveryNotePrintPage } from './pages/DeliveryNotePrintPage.js';
import { QuotePrintPage } from './pages/QuotePrintPage.js';
import { QuotesPage } from './pages/QuotesPage.js';
import { RecurringBillingPage } from './pages/RecurringBillingPage.js';
import { RulePacksPage } from './pages/RulePacksPage.js';
import { AttachmentsPage } from './pages/AttachmentsPage.js';
import { FixedAssetsPage } from './pages/FixedAssetsPage.js';
import { SubcontractorsPage } from './pages/SubcontractorsPage.js';
import { AccountingExportPage } from './pages/AccountingExportPage.js';
import { BankReconciliationPage } from './pages/BankReconciliationPage.js';
import { PurchaseOrderPrintPage } from './pages/PurchaseOrderPrintPage.js';
import './styles.css';

const PAGES: Record<CanonicalPath, ReactNode> = {
  '/work/overview/home': <HomePage />,
  '/work/overview/dashboard': <DashboardPage />,
  '/work/overview/cashflow': <CashflowPage />,
  '/work/sales/orders': <SalesPage />,
  '/work/sales/quotes': <QuotesPage />,
  '/work/sales/recurring': <RecurringBillingPage />,
  '/work/products/catalog': <ProductsPage />,
  '/work/customers/directory': <CustomersPage />,
  '/work/expenses/ledger': <ExpensesPage />,
  '/work/expenses/attachments': <AttachmentsPage />,
  '/work/assets/register': <FixedAssetsPage />,
  '/work/subcontracts/vendors': <SubcontractorsPage />,
  '/work/tax/report': <TaxReportPage />,
  '/work/tax/checklist': <ChecklistPage />,
  '/work/tax/rules': <RulePacksPage />,
  '/work/documents/library': <DocumentsPage />,
  '/work/accounting/export': <AccountingExportPage />,
  '/work/content/projects': <ContentPage />,
  '/work/system/profile': <ProfilePage />,
  '/work/system/backup': <BackupPage />,
  '/work/system/audit': <AuditPage />,
  '/work/system/settings': <SettingsPage />,
};

const EXTRA_PAGES: Record<ExtraPath, ReactNode> = {
  '/work/sales/reconciliation': <BankReconciliationPage />,
};

const PRINT_PAGES: Record<PrintPath, ReactNode> = {
  'invoice/:orderId': <InvoicePrintPage />,
  'receipt/:orderId': <ReceiptPrintPage />,
  'delivery-note/:orderId': <DeliveryNotePrintPage />,
  'quotes/:id/print': <QuotePrintPage />,
  'purchase-order/:orderId': <PurchaseOrderPrintPage />,
};

const router = createAppRouter(
  (legacyLoader) =>
    createBrowserRouter([
      { path: '/', element: <App />, children: [...buildChildRoutes(PAGES, PRINT_PAGES, legacyLoader), ...buildExtraRoutes(EXTRA_PAGES)] },
    ]),
  window,
);

if (isTauriDesktop() && navigator.userAgent.includes('Windows')) {
  document.documentElement.classList.add('windows-desktop');
}

// 描画前に適用して、保存済みテーマと違う配色が一瞬出るのを防ぐ。
initTheme();

const rootEl = document.getElementById('root');
if (!rootEl) throw new Error('#root が見つかりません');

ReactDOM.createRoot(rootEl).render(
  <React.StrictMode>
    <RouterProvider router={router} />
  </React.StrictMode>,
);

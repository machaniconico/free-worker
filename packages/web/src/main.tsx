import React from 'react';
import ReactDOM from 'react-dom/client';
import { createBrowserRouter, RouterProvider } from 'react-router-dom';
import { App } from './App.js';
import { isTauriDesktop } from './api.js';
import { initTheme } from './lib/theme.js';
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
import { PurchaseOrderPrintPage } from './pages/PurchaseOrderPrintPage.js';
import './styles.css';

const router = createBrowserRouter([
  {
    path: '/',
    element: <App />,
    children: [
      { index: true, element: <HomePage /> },
      { path: 'dashboard', element: <DashboardPage /> },
      { path: 'cashflow', element: <CashflowPage /> },
      { path: 'profile', element: <ProfilePage /> },
      { path: 'checklist', element: <ChecklistPage /> },
      { path: 'products', element: <ProductsPage /> },
      { path: 'sales', element: <SalesPage /> },
      { path: 'expenses', element: <ExpensesPage /> },
      { path: 'attachments', element: <AttachmentsPage /> },
      { path: 'fixed-assets', element: <FixedAssetsPage /> },
      { path: 'subcontractors', element: <SubcontractorsPage /> },
      { path: 'accounting-export', element: <AccountingExportPage /> },
      { path: 'purchase-order/:orderId', element: <PurchaseOrderPrintPage /> },
      { path: 'backup', element: <BackupPage /> },
      { path: 'documents', element: <DocumentsPage /> },
      { path: 'customers', element: <CustomersPage /> },
      { path: 'content', element: <ContentPage /> },
      { path: 'audit', element: <AuditPage /> },
      { path: 'tax', element: <TaxReportPage /> },
      { path: 'quotes', element: <QuotesPage /> },
      { path: 'quotes/:id/print', element: <QuotePrintPage /> },
      { path: 'recurring', element: <RecurringBillingPage /> },
      { path: 'invoice/:orderId', element: <InvoicePrintPage /> },
      { path: 'receipt/:orderId', element: <ReceiptPrintPage /> },
      { path: 'delivery-note/:orderId', element: <DeliveryNotePrintPage /> },
      { path: 'settings', element: <SettingsPage /> },
      { path: 'rule-packs', element: <RulePacksPage /> },
    ],
  },
]);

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
